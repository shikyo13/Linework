use serde_json::{Value, json};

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
