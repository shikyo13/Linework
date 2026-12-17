#[cfg(windows)]
use crate::search::{path_key, OpenBuffer};
#[cfg(windows)]
use crate::text::open_text;
use regex::Regex;
use std::collections::{HashMap, HashSet};
#[cfg(windows)]
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    OnceLock,
};
use tree_sitter::{Language, Parser, Query, QueryCursor, StreamingIterator};

#[derive(Clone, Debug)]
pub struct Symbol {
    pub name: String,
    pub kind: String,
    pub path: PathBuf,
    pub offset: u64,
    pub line: u64,
    pub column: u64,
}
#[derive(Clone, Debug)]
struct Use {
    file: u32,
    line: u32,
    column: u32,
    offset: u32,
}
#[derive(Default, Clone, Debug)]
pub struct Index {
    pub symbols: Vec<Symbol>,
    pub files: Vec<PathBuf>,
    pub all_files: Vec<PathBuf>,
    /// Ranked on the worker so opening a large workspace keeps the UI responsive.
    pub completion_words: Vec<String>,
    pub skipped: usize,
    pub cancelled: bool,
    pub limited: bool,
    pub issues: Vec<String>,
    uses: HashMap<String, Vec<Use>>,
    words: HashMap<String, u32>,
    count: usize,
}
impl Index {
    pub fn vocabulary(&self, limit: usize) -> Vec<String> {
        let mut rows: Vec<_> = self.words.iter().collect();
        rows.sort_unstable_by(|(a, ac), (b, bc)| bc.cmp(ac).then_with(|| a.cmp(b)));
        rows.into_iter()
            .take(limit)
            .map(|(name, _)| name.clone())
            .collect()
    }
    pub fn definitions(&self, name: &str) -> Vec<Symbol> {
        self.symbols
            .iter()
            .filter(|s| s.name == name)
            .cloned()
            .collect()
    }
    pub fn references(&self, name: &str) -> Vec<Symbol> {
        self.uses
            .get(name)
            .into_iter()
            .flatten()
            .map(|u| Symbol {
                name: name.to_owned(),
                kind: "use".into(),
                path: self.files[u.file as usize].clone(),
                line: u.line as u64,
                column: u.column as u64,
                offset: u.offset as u64,
            })
            .collect()
    }
    pub fn complete(&self, prefix: &str, limit: usize) -> Vec<String> {
        if prefix.is_empty() || limit == 0 {
            return Vec::new();
        }
        let low = prefix.to_lowercase();
        let mut rows: Vec<_> = self
            .words
            .iter()
            .filter(|(word, _)| word.as_str() != prefix && word.to_lowercase().starts_with(&low))
            .collect();
        rows.sort_unstable_by(|(a, ac), (b, bc)| {
            b.starts_with(prefix)
                .cmp(&a.starts_with(prefix))
                .then_with(|| bc.cmp(ac))
                .then_with(|| a.cmp(b))
        });
        rows.into_iter()
            .take(limit)
            .map(|(word, _)| word.clone())
            .collect()
    }
}
pub const MAX_SYMBOL_SOURCE: usize = 4 * 1024 * 1024;
const MAX_USES: usize = 1_000_000;

#[cfg(windows)]
pub fn index(root: &Path, cancel: &AtomicBool) -> Index {
    index_with_buffers(root, &[], cancel)
}
#[cfg(windows)]
pub fn index_with_buffers(root: &Path, buffers: &[OpenBuffer], cancel: &AtomicBool) -> Index {
    let mut index = Index::default();
    let mut seen = HashSet::new();
    for b in buffers {
        if crate::relative_path(&b.path, root).is_none() || !seen.insert(path_key(&b.path)) {
            continue;
        }
        index.all_files.push(b.path.clone());
        if b.text.len() > MAX_SYMBOL_SOURCE {
            index.skipped += 1;
            continue;
        }
        index_source(&mut index, &b.path, &b.text, cancel);
    }
    // The files a folder search reads, by the same walk and rules, in path order.
    let options = linework_search::walk::Options {
        ignore: true,
        gitignore_anywhere: true,
        skip_folders: crate::search::SKIPPED_FOLDERS,
        base: Some(root),
        ..Default::default()
    };
    let listed = linework_search::walk::walk(root, options, Vec::new, |mine: &mut Vec<(String, u64)>, found| {
        if !cancel.load(Ordering::Relaxed) {
            mine.push((found.path.to_owned(), found.size));
        }
    });
    let mut files: Vec<(String, u64)> = match listed {
        Ok(lists) => lists.into_iter().flatten().collect(),
        Err(e) => {
            index.issues.push(format!("{}: {e}", root.display()));
            Vec::new()
        }
    };
    files.sort_by_cached_key(|(path, _)| path.to_uppercase());
    let separator = std::path::MAIN_SEPARATOR_STR;
    for (relative, size) in files {
        if cancel.load(Ordering::Relaxed) {
            index.cancelled = true;
            break;
        }
        let path = root.join(relative.replace('/', separator));
        let path = path.as_path();
        if seen.contains(&path_key(path)) {
            continue;
        }
        index.all_files.push(path.into());
        if index.limited || lang(path).is_none() {
            continue;
        }
        if size > MAX_SYMBOL_SOURCE as u64 {
            index.skipped += 1;
            continue;
        }
        let Ok((r, enc, bom)) = open_text(path) else {
            index.skipped += 1;
            continue;
        };
        let mut text = String::new();
        let mut result = r
            .take(MAX_SYMBOL_SOURCE as u64 + 1)
            .read_to_string(&mut text);
        if result
            .as_ref()
            .is_err_and(|e| e.kind() == std::io::ErrorKind::InvalidData)
            && enc == crate::text::Encoding::Utf8
            && bom == 0
        {
            text.clear();
            result = std::fs::File::open(path)
                .and_then(|f| crate::text::reader_as(f, crate::text::Encoding::Windows1252, 0))
                .and_then(|(r, _, _)| {
                    r.take(MAX_SYMBOL_SOURCE as u64 + 1)
                        .read_to_string(&mut text)
                });
        }
        if result.is_err() || text.len() > MAX_SYMBOL_SOURCE {
            index.skipped += 1;
            continue;
        }
        index_source(&mut index, path, &text, cancel);
    }
    index
        .symbols
        .sort_by(|a, b| a.path.cmp(&b.path).then(a.offset.cmp(&b.offset)));
    if !index.cancelled {
        index.completion_words = index.vocabulary(8000);
    }
    index
}
/// Function list for an in-memory editor buffer, including unsaved edits.
pub fn symbols_for_file(path: &Path, text: &str) -> Vec<Symbol> {
    index_file(path, text).symbols
}
pub fn index_file(path: &Path, text: &str) -> Index {
    index_file_as(path, text, lang(path))
}
/// The editor can supply the parser selected by detection or by a manual override.
pub fn index_file_as(path: &Path, text: &str, language: Option<&str>) -> Index {
    if text.len() > MAX_SYMBOL_SOURCE {
        return Index::default();
    }
    let mut index = Index::default();
    if let Some(language) = language {
        index_language(&mut index, path, text, language, &AtomicBool::new(false));
    }
    index
}
#[cfg(windows)]
pub fn references(root: &Path, name: &str, cancel: &AtomicBool) -> Vec<Symbol> {
    index(root, cancel).references(name)
}

/// One place where a name appears in code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    /// Byte position in the text, and line and column (in characters) from 1.
    pub offset: usize,
    pub line: u64,
    pub column: u64,
    /// The kind of definition (`function`, `class`...), or None for a use.
    pub definition: Option<String>,
}

/// Where `name` is defined and used in one file, by the same rules as the
/// outline and the reference index: definitions from the language's tags
/// query, uses from identifiers in parsed code, so names in comments and
/// strings are not uses. Languages with a line outline give definitions only.
pub fn places(path: &Path, text: &str, name: &str) -> Vec<Place> {
    let mut found = Vec::new();
    let Some(key) = lang(path) else { return found };
    if text.len() > MAX_SYMBOL_SOURCE || name.is_empty() {
        return found;
    }
    let column = |offset: usize| {
        let start = text[..offset].rfind('\n').map_or(0, |at| at + 1);
        text[start..offset].chars().count() as u64 + 1
    };
    let line = |offset: usize| text.as_bytes()[..offset].iter().filter(|&&b| b == b'\n').count() as u64 + 1;
    if let Some(pattern) = outline_re(key) {
        let mut at = 0;
        let kind = if key == "markdown" { "heading" } else { "definition" };
        for s in text.split_inclusive('\n') {
            if let Some(m) = pattern.captures(s.trim_end_matches(['\n', '\r'])).and_then(|c| c.iter().skip(1).flatten().next()) {
                if m.as_str() == name {
                    let offset = at + m.start();
                    found.push(Place { offset, line: line(offset), column: column(offset), definition: Some(kind.into()) });
                }
            }
            at += s.len();
        }
        return found;
    }
    let Some(Ok(grammar)) = grammar(key) else { return found };
    let mut parser = Parser::new();
    if parser.set_language(&grammar.lang).is_err() {
        return found;
    }
    let Some(tree) = parser.parse(text, None) else { return found };
    let mut declared = HashSet::new();
    let mut cursor = QueryCursor::new();
    let mut matches = cursor.matches(&grammar.tags, tree.root_node(), text.as_bytes());
    let labels = grammar.tags.capture_names();
    while let Some(m) = matches.next() {
        let Some(kind) = m.captures.iter().find_map(|c| labels[c.index as usize].strip_prefix("definition.")) else { continue };
        let Some(c) = m.captures.iter().find(|c| labels[c.index as usize] == "name") else { continue };
        if text.get(c.node.byte_range()) == Some(name) && declared.insert(c.node.start_byte()) {
            let offset = c.node.start_byte();
            found.push(Place { offset, line: c.node.start_position().row as u64 + 1, column: column(offset), definition: Some(kind.into()) });
        }
    }
    let mut walk = tree.walk();
    loop {
        let node = walk.node();
        let kind = node.kind();
        if (kind == "identifier" || kind.ends_with("_identifier") || kind == "field_name")
            && node.child_count() == 0
            && text.get(node.byte_range()) == Some(name)
            && !declared.contains(&node.start_byte())
        {
            let offset = node.start_byte();
            found.push(Place { offset, line: node.start_position().row as u64 + 1, column: column(offset), definition: None });
        }
        if walk.goto_first_child() {
            continue;
        }
        while !walk.goto_next_sibling() {
            if !walk.goto_parent() {
                found.sort_by_key(|p| p.offset);
                return found;
            }
        }
    }
}

/// The definition around a place in a file: a function, class, method or
/// type, or for line outlines such as Markdown a heading and its section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scope {
    pub name: String,
    pub kind: String,
    /// First and last line, counted from 1.
    pub line: u64,
    pub end_line: u64,
}

/// Every definition in a file in the order it starts, each with how many
/// other definitions it lies inside: the file's outline, with the lines each
/// part spans. Empty for languages without an outline and for text over the
/// outline's size limit.
pub fn outline(path: &Path, text: &str) -> Vec<(usize, Scope)> {
    let Some(mut found) = definitions(path, text) else { return Vec::new() };
    // Outer before inner where two start together. A node the tags query
    // names twice (a method is also a function) counts once, under the
    // first name found for it.
    found.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
    found.dedup_by(|later, first| later.0 == first.0 && later.1 == first.1);
    let mut open: Vec<usize> = Vec::new();
    found
        .into_iter()
        .map(|(start, end, scope)| {
            while open.last().is_some_and(|&ends| ends <= start) {
                open.pop();
            }
            open.push(end);
            (open.len() - 1, scope)
        })
        .collect()
}

/// For each byte offset into `text`, the innermost definition that contains
/// it, found as the editor's outline finds definitions. A heading of a line
/// outline reaches until the next one. None outside every definition, for
/// languages without an outline, and for text over the outline's size limit.
pub fn scopes(path: &Path, text: &str, offsets: &[usize]) -> Vec<Option<Scope>> {
    scope_chains(path, text, offsets).into_iter().map(|mut chain| chain.pop()).collect()
}

/// For each byte offset into `text`, every definition that contains it,
/// outermost first: the class, then the method in it, then a function
/// inside that. Empty outside every definition.
pub fn scope_chains(path: &Path, text: &str, offsets: &[usize]) -> Vec<Vec<Scope>> {
    if offsets.is_empty() {
        return Vec::new();
    }
    let Some(found) = definitions(path, text) else { return vec![Vec::new(); offsets.len()] };
    chains(text, &found, offsets)
}

fn chains(text: &str, found: &[(usize, usize, Scope)], offsets: &[usize]) -> Vec<Vec<Scope>> {
    offsets
        .iter()
        .map(|&at| {
            // A node the tags query names twice (a method is also a function)
            // counts once, as the first name found for it.
            let mut around: Vec<&(usize, usize, Scope)> = Vec::new();
            // A definition that starts later on the same line also contains it: the grammar's node for
            // `export function f` starts at `function`, after the line's start (Rust's includes `pub`).
            let bytes = text.as_bytes();
            let contains = |start: usize, end: usize| {
                at < end && (start <= at || (start <= bytes.len() && !bytes[at.min(start)..start].contains(&b'\n')))
            };
            for definition in found.iter().filter(|(start, end, _)| contains(*start, *end)) {
                if !around.iter().any(|seen| seen.0 == definition.0 && seen.1 == definition.1) {
                    around.push(definition);
                }
            }
            // Outermost first: the longest span first.
            around.sort_by(|a, b| (b.1 - b.0).cmp(&(a.1 - a.0)).then(a.0.cmp(&b.0)));
            around.into_iter().map(|(_, _, scope)| scope.clone()).collect()
        })
        .collect()
}

/// Every definition in `text` with its byte span; None for languages without
/// an outline and for text over the outline's size limit.
fn definitions(path: &Path, text: &str) -> Option<Vec<(usize, usize, Scope)>> {
    collect_definitions(path, text, |_, _, _, _| {})
}

/// Definitions and name positions from a single parse of one source snapshot.
/// The table borrows the source so its offsets cannot outlive that snapshot.
pub struct FileDefinitions<'a> {
    text: &'a str,
    spans: Vec<(usize, usize, Scope)>,
    names: Vec<(&'a str, usize, u64, &'static str)>,
}

impl<'a> FileDefinitions<'a> {
    pub fn new(path: &Path, text: &'a str) -> Self {
        let mut names = Vec::new();
        let spans = collect_definitions(path, text, |name, offset, line, kind| {
            names.push((name, offset, line, kind));
        }).unwrap_or_default();
        Self { text, spans, names }
    }

    /// As in `places`, a name tagged twice keeps its first definition.
    /// There is no need to walk all uses of the name just to discard them.
    pub fn named(&self, name: &str) -> Vec<(Place, Vec<Scope>)> {
        if name.is_empty() {
            return Vec::new();
        }
        let mut places: Vec<_> = self.names.iter().filter(|t| t.0 == name).map(|&(_, offset, line, kind)| {
            let start = self.text[..offset].rfind('\n').map_or(0, |at| at + 1);
            let column = self.text[start..offset].chars().count() as u64 + 1;
            Place { offset, line, column, definition: Some(kind.into()) }
        }).collect();
        places.sort_by_key(|p| p.offset);
        places.dedup_by_key(|p| p.offset);
        let offsets: Vec<_> = places.iter().map(|p| p.offset).collect();
        places.into_iter().zip(chains(self.text, &self.spans, &offsets)).collect()
    }
}

fn collect_definitions<'a>(
    path: &Path,
    text: &'a str,
    mut record: impl FnMut(&'a str, usize, u64, &'static str),
) -> Option<Vec<(usize, usize, Scope)>> {
    let key = lang(path)?;
    if text.len() > MAX_SYMBOL_SOURCE {
        return None;
    }
    // (start byte, end byte, scope); the innermost is the shortest that contains.
    let mut found: Vec<(usize, usize, Scope)> = Vec::new();
    if let Some(pattern) = outline_re(key) {
        let mut at = 0;
        let kind = if key == "markdown" { "heading" } else { "definition" };
        let mut heads: Vec<(usize, u64, String)> = Vec::new();
        for (row, s) in text.split_inclusive('\n').enumerate() {
            if let Some(m) = pattern.captures(s.trim_end_matches(['\n', '\r'])).and_then(|c| c.iter().skip(1).flatten().next()) {
                record(m.as_str(), at + m.start(), row as u64 + 1, kind);
                heads.push((at, row as u64 + 1, m.as_str().into()));
            }
            at += s.len();
        }
        let lines = text.split_inclusive('\n').count().max(1) as u64;
        for (i, (start, line, name)) in heads.iter().enumerate() {
            let (end, end_line) = heads.get(i + 1).map_or((text.len() + 1, lines), |next| (next.0, next.1 - 1));
            found.push((*start, end, Scope { name: name.clone(), kind: kind.into(), line: *line, end_line }));
        }
    } else if let Some(Ok(grammar)) = grammar(key) {
        let mut parser = Parser::new();
        parser.set_language(&grammar.lang).ok()?;
        let tree = parser.parse(text, None)?;
        let mut cursor = QueryCursor::new();
        let mut matches = cursor.matches(&grammar.tags, tree.root_node(), text.as_bytes());
        let labels = grammar.tags.capture_names();
        while let Some(m) = matches.next() {
            let Some((kind, node)) = m.captures.iter().find_map(|c| labels[c.index as usize].strip_prefix("definition.").map(|k| (k, c.node))) else {
                continue;
            };
            let Some(tag) = m.captures.iter().find(|c| labels[c.index as usize] == "name") else { continue };
            let Some(name) = text.get(tag.node.byte_range()) else { continue };
            record(name, tag.node.start_byte(), tag.node.start_position().row as u64 + 1, kind);
            if name.is_empty() || name.len() > 256 {
                continue;
            }
            let node = whole_function(node);
            let scope = Scope { name: name.into(), kind: kind.into(), line: node.start_position().row as u64 + 1, end_line: node.end_position().row as u64 + 1 };
            found.push((node.start_byte(), node.end_byte(), scope));
        }
    }
    Some(found)
}

/// C and C++ tag a function by its declarator (`Circle::area()`), which spans only the head; where that declarator
/// belongs to a function definition, the definition with its body is what the function spans. A declaration
/// without a body keeps its declarator.
fn whole_function(node: tree_sitter::Node<'_>) -> tree_sitter::Node<'_> {
    let mut up = node;
    while up.kind().ends_with("declarator") {
        match up.parent() {
            Some(parent) => up = parent,
            None => return node,
        }
    }
    if up.kind() == "function_definition" && up.id() != node.id() { up } else { node }
}

fn lang(path: &Path) -> Option<&'static str> {
    Some(
        match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "rs" => "rust",
            "py" | "pyi" | "pyw" => "python",
            "js" | "mjs" | "jsx" | "cjs" => "javascript",
            "ts" | "mts" | "cts" => "typescript",
            "tsx" => "tsx",
            "go" => "go",
            "c" => "c",
            "h" | "hpp" | "hxx" | "cpp" | "cc" | "cxx" => "cpp",
            "cs" => "csharp",
            "java" => "java",
            "ps1" | "psm1" => "powershell",
            "sh" | "bash" | "zsh" => "shell",
            "md" | "mdx" | "markdown" => "markdown",
            "sql" => "sql",
            "rb" => "ruby",
            "lua" => "lua",
            _ => return None,
        },
    )
}

struct Grammar {
    lang: Language,
    tags: Query,
}
/// One language's grammar and tags query, built the first time a file in that
/// language is met. Building all ten takes about 55 ms, most of it the larger
/// queries, and a call that reads one file needs one.
fn grammar(key: &str) -> Option<&'static Result<Grammar, String>> {
    const NAMES: [&str; 10] = ["rust", "python", "javascript", "typescript", "tsx", "go", "c", "cpp", "csharp", "java"];
    const UNBUILT: OnceLock<Result<Grammar, String>> = OnceLock::new();
    static BUILT: [OnceLock<Result<Grammar, String>>; 10] = [UNBUILT; 10];
    let at = NAMES.iter().position(|name| *name == key)?;
    Some(BUILT[at].get_or_init(|| {
        // TypeScript's distributed query augments JavaScript. Stable common
        // node names are used here across TS/TSX grammar versions.
        let js_compatible = r#"
         (function_declaration name: (identifier) @name) @definition.function
         (method_definition name: (property_identifier) @name) @definition.method
         (class_declaration name: (type_identifier) @name) @definition.class
         (variable_declarator name: (identifier) @name value: (arrow_function)) @definition.function
         (type_alias_declaration name: (type_identifier) @name) @definition.type
         (enum_declaration name: (identifier) @name) @definition.enum
        "#;
        let ts = format!("{}\n{}", tree_sitter_typescript::TAGS_QUERY, js_compatible);
        let (language, source) = match key {
            "rust" => (tree_sitter_rust::LANGUAGE, tree_sitter_rust::TAGS_QUERY),
            "python" => (tree_sitter_python::LANGUAGE, tree_sitter_python::TAGS_QUERY),
            "javascript" => (tree_sitter_javascript::LANGUAGE, tree_sitter_javascript::TAGS_QUERY),
            "typescript" => (tree_sitter_typescript::LANGUAGE_TYPESCRIPT, ts.as_str()),
            "tsx" => (tree_sitter_typescript::LANGUAGE_TSX, ts.as_str()),
            "go" => (tree_sitter_go::LANGUAGE, tree_sitter_go::TAGS_QUERY),
            "c" => (tree_sitter_c::LANGUAGE, tree_sitter_c::TAGS_QUERY),
            "cpp" => (tree_sitter_cpp::LANGUAGE, tree_sitter_cpp::TAGS_QUERY),
            "csharp" => (tree_sitter_c_sharp::LANGUAGE, tree_sitter_c_sharp::TAGS_QUERY),
            _ => (tree_sitter_java::LANGUAGE, tree_sitter_java::TAGS_QUERY),
        };
        let language: Language = language.into();
        Query::new(&language, source).map(|tags| Grammar { lang: language, tags }).map_err(|e| e.to_string())
    }))
}
fn outline_re(lang: &str) -> Option<&'static Regex> {
    static SIMPLE: OnceLock<HashMap<&str, Regex>> = OnceLock::new();
    SIMPLE.get_or_init(||[
        ("powershell",r"(?i)^\s*(?:function|filter|class|enum)\s+([\w-]+)"),
        ("shell",r"^\s*(?:function\s+([\w-]+)|([\w-]+)\s*\(\s*\)\s*\{)"),
        ("ruby",r"^\s*(?:def|class|module)\s+([\w.:!?]+)"),
        ("lua",r"^\s*(?:local\s+)?function\s+([\w.:]+)"),
        ("markdown",r"^\s{0,3}#{1,6}\s+(.+?)\s*#*\s*$"),
        ("sql",r#"(?i)^\s*create\s+(?:or\s+replace\s+)?(?:table|view|procedure|function|index|trigger)\s+(?:if\s+not\s+exists\s+)?([\w."\[\]]+)"#),
    ].into_iter().map(|(k,p)|(k,Regex::new(p).unwrap())).collect()).get(lang)
}
/// Translate Tree-sitter byte columns while walking names in source order.
/// Counting from line start for each name is quadratic on minified code.
#[derive(Default)]
struct ColumnCursor {
    line_start: usize,
    position: usize,
    column: u32,
}
impl ColumnCursor {
    fn at(&mut self, text: &str, byte: usize, byte_column: usize) -> u32 {
        let line_start = byte - byte_column;
        if line_start != self.line_start || byte < self.position {
            self.line_start = line_start;
            self.position = line_start;
            self.column = 0;
        }
        self.column += text[self.position..byte].chars().count() as u32;
        self.position = byte;
        self.column + 1
    }
}
#[cfg(windows)]
fn index_source(index: &mut Index, path: &Path, text: &str, cancel: &AtomicBool) {
    let Some(key) = lang(path) else {
        return;
    };
    index_language(index, path, text, key, cancel);
}
fn index_language(index: &mut Index, path: &Path, text: &str, key: &str, cancel: &AtomicBool) {
    let file = index.files.len() as u32;
    index.files.push(path.into());
    if let Some(pattern) = outline_re(key) {
        let mut at = 0;
        for (row, s) in text.split_inclusive(['\n']).enumerate() {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            if let Some(m) = pattern
                .captures(s.trim_end_matches(['\n', '\r']))
                .and_then(|c| c.iter().skip(1).flatten().next())
            {
                index.symbols.push(Symbol {
                    name: m.as_str().into(),
                    kind: if key == "markdown" {
                        "heading"
                    } else {
                        "definition"
                    }
                    .into(),
                    path: path.into(),
                    offset: (at + m.start()) as u64,
                    line: row as u64 + 1,
                    column: s[..m.start()].chars().count() as u64 + 1,
                });
                *index.words.entry(m.as_str().into()).or_default() += 1;
            }
            at += s.len();
        }
        return;
    }
    let Some(grammar) = grammar(key) else {
        return;
    };
    let grammar = match grammar {
        Ok(g) => g,
        Err(reason) => {
            index.issues.push(format!("{key} symbols: {reason}"));
            return;
        }
    };
    let mut parser = Parser::new();
    if parser.set_language(&grammar.lang).is_err() {
        return;
    }
    let mut cancel_parse = |_: &tree_sitter::ParseState| cancel.load(Ordering::Relaxed);
    let source = text.as_bytes();
    let Some(tree) = parser.parse_with_options(
        &mut |i, _| source.get(i..).unwrap_or_default(),
        None,
        Some(tree_sitter::ParseOptions::new().progress_callback(&mut cancel_parse)),
    ) else {
        return;
    };
    let mut query_cursor = QueryCursor::new();
    let mut matches = query_cursor.matches(&grammar.tags, tree.root_node(), source);
    let mut declared = HashSet::new();
    let mut columns = ColumnCursor::default();
    while let Some(m) = matches.next() {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let labels = grammar.tags.capture_names();
        let Some(kind) = m
            .captures
            .iter()
            .find_map(|c| labels[c.index as usize].strip_prefix("definition."))
        else {
            continue;
        };
        let Some(c) = m
            .captures
            .iter()
            .find(|c| labels[c.index as usize] == "name")
        else {
            continue;
        };
        if !declared.insert(c.node.start_byte()) {
            continue;
        }
        let Some(name) = text
            .get(c.node.byte_range())
            .filter(|n| !n.is_empty() && n.len() <= 256)
        else {
            continue;
        };
        let point = c.node.start_position();
        let column = columns.at(text, c.node.start_byte(), point.column);
        index.symbols.push(Symbol {
            name: name.into(),
            kind: kind.into(),
            path: path.into(),
            offset: c.node.start_byte() as u64,
            line: point.row as u64 + 1,
            column: column as u64,
        });
    }
    // Collect identifiers from the syntax tree, avoiding strings and comments.
    // A reference is a spelling match within parsed code, not a type-checked binding.
    let mut cursor = tree.walk();
    let mut columns = ColumnCursor::default();
    let mut visited = 0;
    loop {
        visited += 1;
        if visited % 1024 == 0 && cancel.load(Ordering::Relaxed) {
            break;
        }
        let node = cursor.node();
        let kind = node.kind();
        let pos = node.start_byte();
        if (kind == "identifier" || kind.ends_with("_identifier") || kind == "field_name")
            && node.child_count() == 0
        {
            if let Some(name) = text
                .get(node.byte_range())
                .filter(|n| !n.is_empty() && n.len() <= 128)
            {
                let freq = index.words.entry(name.into()).or_default();
                *freq = freq.saturating_add(1);
                if !declared.contains(&pos) {
                    let p = node.start_position();
                    index.uses.entry(name.into()).or_default().push(Use {
                        file,
                        line: p.row as u32 + 1,
                        // Only the public display column needs scalar counting.
                        column: columns.at(text, pos, p.column),
                        offset: pos as u32,
                    });
                    index.count += 1;
                    if index.count >= MAX_USES {
                        index.limited = true;
                        break;
                    }
                }
            }
        }
        if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return;
            }
        }
    }
}
