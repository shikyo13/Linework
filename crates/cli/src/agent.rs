//! Structured requests shared between the CLI and the MCP server.
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io::{self, Read, Write},
};

pub fn options(words: &[String], allowed: &[&str]) -> Result<HashMap<String, String>, String> {
    let mut values = HashMap::new();
    for pair in words.chunks(2) {
        if pair.len() != 2
            || !allowed.contains(&pair[0].as_str())
            || values.insert(pair[0].clone(), pair[1].clone()).is_some()
        {
            return Err(format!("unexpected, duplicate or incomplete option {}", pair[0]));
        }
    }
    Ok(values)
}

// Remove complete rows from the least important section first. Always return
// a valid JSON object or a clear error when even its metadata cannot fit.
pub fn limit(mut value: Value, budget: usize, keys: &[&str]) -> Result<Value, String> {
    let mut bytes = value.to_string().len() + 1;
    if bytes <= budget {
        return Ok(value);
    }
    value["incomplete"] = json!(true);
    value["truncated"] = json!(true);
    bytes = value.to_string().len() + 1;
    // Keep a representative of every section when possible.
    for floor in [2, 1, 0] {
        for key in keys {
            if let Some(items) = value[*key].as_array_mut() {
                while bytes > budget && items.len() > floor {
                    let removed = items.pop().unwrap();
                    bytes -= removed.to_string().len() + usize::from(!items.is_empty());
                }
            }
        }
    }
    if bytes > budget {
        return Err(format!("budget too small for {bytes} bytes of metadata"));
    }
    Ok(value)
}

fn input(args: &[String]) -> Result<Value, String> {
    let [file] = args else {
        return Err("give one JSON request file, or - for standard input".into());
    };
    let mut text = String::new();
    if file == "-" {
        io::stdin()
            .take(4_194_305)
            .read_to_string(&mut text)
            .map_err(|e| e.to_string())?;
        if text.len() > 4_194_304 {
            return Err("request exceeds 4 MiB".into());
        }
    } else {
        text = crate::read::code(file)?;
    }
    serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| e.to_string())
}

pub fn run(name: &str, args: &[String], out: &mut dyn Write) -> Result<i32, String> {
    let (data, status) = match name {
        "edit" => {
            let plan = match args {
                [op] if op == "--list" => json!({"list":true}),
                [op, id] if matches!(op.as_str(), "--apply" | "--undo" | "--recover") => {
                    json!({(op.trim_start_matches("--")):id})
                }
                _ => {
                    let preview = input(args)?;
                    if !preview["changes"].is_array() {
                        return Err("a plan file must contain changes for preview".into());
                    }
                    preview
                }
            };
            (call(name, plan)?, 0)
        }
        "context" => (crate::context::cli(args)?, 0),
        "batch" => (call(name, input(args)?)?, 0),
        "diagnose" => crate::diagnose::run(args)?,
        _ => return Err(format!("unknown tool {name}")),
    };
    writeln!(out, "{data}")
        .and_then(|_| out.flush())
        .map_err(|e| e.to_string())?;
    Ok(status)
}

pub fn call(name: &str, input: Value) -> Result<Value, String> {
    match name {
        "edit" => crate::editfile::run(
            serde_json::from_value(input).map_err(|e| e.to_string())?,
            &crate::profile(),
        ),
        "context" => crate::context::run(serde_json::from_value(input).map_err(|e| e.to_string())?),
        "batch" => crate::batch::run(serde_json::from_value(input).map_err(|e| e.to_string())?),
        "diagnose" => crate::diagnose::summarize(serde_json::from_value(input).map_err(|e| e.to_string())?),
        _ => Err(format!("unknown tool {name}")),
    }
}

pub fn schemas() -> Vec<Value> {
    let budget = json!({"type":"integer","minimum":0});
    let text = json!({"type":"string"});
    let tool = |name: &str, description: &str, properties: Value, required: &[&str]| {
        json!({
            "name":name,"description":description,
            "inputSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false}
        })
    };
    vec![
        tool("edit","Preview coordinated UTF-8 edits using changes. Apply a returned id explicitly with apply. Undo it with undo, or recover an interrupted write with recover. List ids with list=true.",json!({
            "apply":text,"undo":text,"recover":text,"list":{"type":"boolean"},"changes":{"type":"array","minItems":1,"maxItems":256,
            "items":{"type":"object","properties":{"path":text,"old":text,"new":text,"line":{"type":"integer","minimum":1},"blake3":text},
            "required":["path","old","new"],"additionalProperties":false}}}),&[]),
        tool("context","Return changed hunks since a Git base (default HEAD), or focus on at=FILE:LINE under root. Includes enclosing definitions, possible callers, tests and BLAKE3 hashes.",json!({"root":text,"at":text,"base":text,"budget":budget}),&[]),
        tool("batch","Group independent show requests by file and return answers in input order. Give paths to files only.",json!({"budget":budget,"requests":{"type":"array","minItems":1,"maxItems":64,"items":{"type":"object","properties":{"path":text,"names":{"type":"array","items":text},"budget":budget},"required":["path","names"],"additionalProperties":false}}}),&["requests"]),
        tool("diagnose","Extract failures, compiler spans and rerun targets from a local build or test log. Use lw diagnose -- COMMAND to capture a new run.",json!({"log":text,"exit_code":{"type":"integer"},"budget":budget}),&["log"]),
    ]
}
