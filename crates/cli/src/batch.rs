//! Only group independent definition reads. A write or any unknown message
//! ends a group. No added timer and no snapshot survives a group.
use crate::read::{code, ShowSource};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::BTreeMap, io::BufRead, path::Path};

const GROUP: usize = 64;
const DEFAULT: usize = 100_000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub path: String,
    pub names: Vec<String>,
    pub budget: Option<usize>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Batch {
    requests: Vec<Request>,
    budget: Option<usize>,
}

type Answer = Result<String, String>;

fn render(requests: Vec<Request>) -> (usize, Vec<Answer>) {
    let mut files = BTreeMap::new();
    let mut answers: Vec<Answer> = vec![Err("unanswered request".into()); requests.len()];
    for (i, req) in requests.into_iter().enumerate() {
        files.entry(req.path.clone()).or_insert_with(Vec::new).push((i, req));
    }
    let count = files.len();
    let work = |(path, items): (String, Vec<(usize, Request)>)| {
        let text = code(&path);
        let source = text.as_ref().map(|s| ShowSource::new(&path, s));
        items
            .into_iter()
            .map(|(i, req)| {
                let answer = match &source {
                    Err(e) => Err((*e).clone()),
                    Ok(_) if req.names.is_empty() || req.names.iter().any(String::is_empty) => {
                        Err("give nonempty names".into())
                    }
                    Ok(file) => file.request(&req.names, req.budget.unwrap_or(DEFAULT)),
                };
                (i, answer)
            })
            .collect::<Vec<_>>()
    };
    let mut jobs: Vec<_> = files.into_iter().collect();
    let groups = if jobs.len() == 1 {
        vec![work(jobs.pop().unwrap())]
    } else {
        linework_project::change::each_owned(jobs, work)
    };
    for (i, result) in groups.into_iter().flatten() {
        answers[i] = result;
    }
    (count, answers)
}

pub fn run(mut batch: Batch) -> Result<Value, String> {
    if !(1..=GROUP).contains(&batch.requests.len()) {
        return Err(format!("give 1 to {GROUP} requests"));
    }
    let budget = batch.budget.unwrap_or(DEFAULT);
    let n = batch.requests.len();
    for req in &mut batch.requests {
        req.budget = Some(req.budget.unwrap_or(budget).min(budget));
    }
    let (files, answers) = render(batch.requests);
    let rows: Vec<_> = answers
        .into_iter()
        .enumerate()
        .map(|(i, res)| match res {
            Ok(text) => json!({"index":i,"text":text}),
            Err(err) => json!({"index":i,"error":err}),
        })
        .collect();
    let incomplete = rows
        .iter()
        .any(|r| r.get("error").is_some() || r["text"].as_str().is_some_and(|s| s.ends_with(" bytes (--budget)\n")));
    crate::agent::limit(
        json!({"requests":n,"files":files,"results":rows,"incomplete":incomplete}),
        budget,
        &["results"],
    )
}

// Match the simple subset of show handled above. Everything else, including
// directory walks, goes through normal argument parsing with its own flags.
fn simple(msg: &Value) -> Option<(Value, Request)> {
    if msg["method"] != "tools/call" || msg["params"]["name"] != "show" || msg["id"].is_null() {
        return None;
    }
    let fields = msg["params"]["arguments"].as_object()?;
    if fields
        .keys()
        .any(|k| !matches!(k.as_str(), "paths" | "names" | "budget"))
    {
        return None;
    }
    let [path] = fields.get("paths")?.as_array()?.as_slice() else {
        return None;
    };
    let path = path.as_str()?;
    if path.is_empty() || path == "-" || Path::new(path).is_dir() {
        return None;
    }
    let names: Vec<String> = serde_json::from_value(fields.get("names")?.clone()).ok()?;
    if names.is_empty() || names.iter().any(String::is_empty) {
        return None;
    }
    let budget = match fields.get("budget") {
        None | Some(Value::Null) => None,
        Some(v) => Some(usize::try_from(v.as_u64()?).ok()?),
    };
    Some((
        msg["id"].clone(),
        Request {
            names,
            path: path.into(),
            budget,
        },
    ))
}

pub fn queued(reader: &mut std::io::BufReader<impl std::io::Read>, first: &Value) -> Option<Vec<(Value, Answer)>> {
    if !reader.buffer().contains(&b'\n') {
        return None;
    }
    let mut calls = vec![simple(first)?];
    while calls.len() < GROUP {
        let bytes = reader.buffer();
        let Some(end) = memchr::memchr(b'\n', bytes) else { break };
        let Some(next) = serde_json::from_slice(&bytes[..end]).ok().as_ref().and_then(simple) else {
            break;
        };
        calls.push(next);
        reader.consume(end + 1);
    }
    if calls.len() == 1 {
        return None;
    }
    let (ids, requests): (Vec<_>, Vec<_>) = calls.into_iter().unzip();
    let (_, answers) = render(requests);
    Some(ids.into_iter().zip(answers).collect())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn read_ahead_stops_at_the_first_non_show_request() {
        let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"show","arguments":{"paths":["Cargo.toml"],"names":["version"]}}});
        let barrier = json!({"method":"tools/call","id":2,"params":{"name":"edit","arguments":{}}});
        let data = format!("{request}\n{barrier}\n{request}\n");
        let mut reader = std::io::BufReader::new(data.as_bytes());
        assert!(queued(&mut reader, &request).is_none());
        reader.fill_buf().unwrap();
        let replies = queued(&mut reader, &request).unwrap();
        assert_eq!(replies.len(), 2);
        assert_eq!(replies[0].1, replies[1].1);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&line).unwrap(), barrier);
    }
}
