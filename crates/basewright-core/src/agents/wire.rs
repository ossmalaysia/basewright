//! What a model provider is sent and what it answers, for the two services an
//! `api` provider can be. A host only carries it: it posts a `Call` and gives
//! `answered` the status and the text that came back.
use super::chatgpt::KIND;
use serde_json::{json, Value};

const ANTHROPIC_VERSION: &str = "2026-10-21";
/// The most pages of a provider's model list that are read.
pub const MODEL_PAGES: usize = 5;

/// One request to a provider. The headers carry its key.
pub struct Call {
    pub url: String,
    pub headers: Vec<(&'static str, String)>,
    pub body: Value,
}

fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max { s.to_string() } else { format!("{}…", s.chars().take(max).collect::<String>()) }
}

/// Never let a key into a message or a record.
pub fn scrub(key: Option<&str>, text: &str) -> String {
    match key {
        Some(k) if !k.is_empty() => text.replace(k, "[key]"),
        _ => text.to_string(),
    }
}

pub fn scrub_model(reply: &mut Value, secrets: &[Option<&str>]) {
    if reply["model"].as_str().is_some_and(|m| secrets.iter().flatten().any(|s| !s.is_empty() && m.contains(s))) {
        reply["model"] = Value::Null;
    }
}

/// The question `request` (`{system, messages, tools, model, effort, max_tokens}`) for this provider.
pub fn chat(provider: &Value, key: Option<&str>, request: &Value) -> Result<Call, String> {
    let base = provider["base_url"].as_str().unwrap_or("");
    let key = key.filter(|k| !k.is_empty());
    if provider["kind"] == KIND {
        let key = key.ok_or(super::chatgpt::AGAIN)?;
        return Ok(Call { url: format!("{base}/responses"), headers: vec![("authorization", format!("Bearer {key}"))], body: responses_body(request) });
    }
    if provider["kind"] == "openai" {
        // a model on this machine or network may need no key
        let headers = key.map(|k| ("authorization", format!("Bearer {k}"))).into_iter().collect();
        return Ok(Call { url: format!("{base}/chat/completions"), headers, body: openai_body(request) });
    }
    let key = key.ok_or("this provider has no API key saved")?;
    Ok(Call { url: format!("{base}/v1/messages"), headers: anthropic_headers(key), body: anthropic_body(request) })
}

/// What came back, as `{text, calls, usage: {in, out}, raw}`, or why there is no answer.
pub fn answered(provider: &Value, key: Option<&str>, status: u16, text: &str) -> Result<Value, String> {
    let reply = if (200..300).contains(&status) && provider["kind"] == KIND {
        responses_reply(text)
    } else if (200..300).contains(&status) {
        serde_json::from_str::<Value>(text).map_err(|_| "the provider's answer was not JSON".to_string())
            .and_then(|v| if provider["kind"] == "openai" { openai_reply(&v) } else { anthropic_reply(&v) })
    } else {
        Err(refused(status, text))
    };
    reply.map(|mut reply| {
        scrub_model(&mut reply, &[key]);
        reply
    }).map_err(|e| scrub(key, &e))
}

fn refused(status: u16, text: &str) -> String {
    let said = serde_json::from_str::<Value>(text).ok().and_then(|v| v["error"]["message"].as_str().or(v["error"].as_str()).or(v["message"].as_str()).map(String::from)).unwrap_or_else(|| clip(text.trim(), 200));
    match status {
        401 | 403 => format!("the provider refused the key ({status}): {}", clip(&said, 200)),
        404 => format!("the provider does not know this address or model (404): {}", clip(&said, 200)),
        429 => format!("the provider's rate or spending limit was reached (429): {}", clip(&said, 200)),
        _ => format!("the provider answered {status}: {}", clip(&said, 300)),
    }
}

/// The small question behind **Check**.
pub fn check_request(provider: &Value) -> Value {
    json!({"system": "Reply with the single word OK.", "messages": [{"role": "user", "text": "Are you there?"}], "tools": [], "model": provider["model"], "max_tokens": 512})
}

pub fn checked(provider: &Value, reply: &Value) -> Value {
    json!({"model": provider["model"], "said": clip(reply["text"].as_str().unwrap_or(""), 80)})
}

fn anthropic_headers(key: &str) -> Vec<(&'static str, String)> {
    vec![("x-api-key", key.to_string()), ("anthropic-version", ANTHROPIC_VERSION.to_string())]
}

// ---- the provider's model list -------------------------------------------

/// Where the list is read (`after`: the next page of it), and with what headers.
pub fn models_call(provider: &Value, key: Option<&str>, after: Option<&str>) -> Result<(String, Vec<(&'static str, String)>), String> {
    let base = provider["base_url"].as_str().unwrap_or("");
    let key = key.filter(|k| !k.is_empty());
    if provider["kind"] == "openai" || provider["kind"] == KIND {
        return Ok((format!("{base}/models"), key.map(|k| ("authorization", format!("Bearer {k}"))).into_iter().collect()));
    }
    let key = key.ok_or("This provider has no API key saved.")?;
    let page = after.map(|id| format!("?after_id={}", crate::path_encode(id))).unwrap_or_default();
    Ok((format!("{base}/v1/models{page}"), anthropic_headers(key)))
}

/// One page of the list, and what the next one starts after.
pub fn models_answered(provider: &Value, status: u16, text: &str) -> Result<(Vec<Value>, Option<String>), String> {
    match status {
        200..=299 => {}
        404 | 405 | 501 => return Err("The provider has no model list endpoint.".into()),
        401 | 403 => return Err("The provider refused the model list request.".into()),
        _ => return Err("The provider did not return a model list.".into()),
    }
    let body: Value = serde_json::from_str(text).map_err(|_| INVALID_MODELS)?;
    if provider["kind"] == KIND {
        return Ok((body["models"].as_array().ok_or(INVALID_MODELS)?.iter().filter(|m| m["visibility"] == "list")
            .filter_map(|m| m["slug"].as_str().map(|id| json!({"id": id, "label": m["display_name"].as_str().unwrap_or(id)}))).collect(), None));
    }
    if provider["kind"] == "openai" {
        return Ok((parse_openai_models(&body)?, None));
    }
    let (models, next) = parse_anthropic_model_page(&body)?;
    Ok((models, next.map(String::from)))
}

/// The list as the settings page gets it: a key that a provider echoes is not in it.
pub fn models_shown(mut models: Vec<Value>, key: Option<&str>) -> Value {
    if let Some(key) = key.filter(|k| !k.is_empty()) {
        models.retain(|model| !model["id"].as_str().unwrap_or("").contains(key));
        for model in &mut models {
            model["label"] = json!(scrub(Some(key), model["label"].as_str().unwrap_or("")));
        }
    }
    json!({"models": models, "source": "provider"})
}

const INVALID_MODELS: &str = "The provider returned an invalid model list.";

fn parse_models(body: &Value, label: &str) -> Result<Vec<Value>, String> {
    if body.get("error").is_some_and(|error| !error.is_null()) {
        return Err(INVALID_MODELS.into());
    }
    body["data"].as_array().ok_or(INVALID_MODELS)?.iter().map(|model| {
        let id = model["id"].as_str().filter(|id| !id.is_empty()).ok_or(INVALID_MODELS)?;
        let label = model[label].as_str().filter(|s| !s.is_empty()).unwrap_or(id);
        Ok(json!({"id": id, "label": label}))
    }).collect()
}

pub fn parse_openai_models(body: &Value) -> Result<Vec<Value>, String> {
    let mut models = parse_models(body, "id")?;
    models.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    Ok(models)
}

fn parse_anthropic_model_page(body: &Value) -> Result<(Vec<Value>, Option<&str>), String> {
    let models = parse_models(body, "display_name")?;
    let next = if body["has_more"].as_bool().ok_or(INVALID_MODELS)? {
        Some(body["last_id"].as_str().filter(|s| !s.is_empty()).ok_or(INVALID_MODELS)?)
    } else {
        None
    };
    Ok((models, next))
}

/// The whole list for a host that can wait in place. `get` answers the status and the text.
pub fn models(provider: &Value, key: Option<&str>, mut get: impl FnMut(&str, &[(&'static str, String)]) -> Result<(u16, String), String>) -> Result<Vec<Value>, String> {
    let (mut models, mut after) = (vec![], None);
    for _ in 0..MODEL_PAGES {
        let (url, headers) = models_call(provider, key, after.as_deref())?;
        let (status, text) = get(&url, &headers)?;
        let (page, next) = models_answered(provider, status, &text)?;
        models.extend(page);
        after = next;
        if after.is_none() { break }
    }
    Ok(models)
}

pub fn thinking_effort(request: &Value) -> Option<&str> {
    request["effort"].as_str().filter(|e| ["low", "medium", "high"].contains(e))
}

/// Claude 4.6 and later choose how much to think from an effort level, and
/// from 4.7 on they refuse a token budget. Claude 4.5 and older, and other
/// models behind an Anthropic-style endpoint, take the budget.
fn adaptive_thinking(model: &str) -> bool {
    let Some((_, name)) = model.split_once("claude-") else { return false };
    // the version is the short numbers: claude-opus-4-20250514 is 4, claude-3-5-haiku-20241022 is 3.5
    let mut version = name.split(['-', '.', '@']).filter(|p| p.len() <= 2).filter_map(|p| p.parse::<u32>().ok());
    let Some(major) = version.next() else { return true };
    (major, version.next().unwrap_or(0)) >= (4, 6)
}

/// Basewright's conversation as Anthropic Messages. An assistant turn goes back
/// exactly as the API sent it (its thinking blocks included), which the
/// newest models require.
pub fn anthropic_body(request: &Value) -> Value {
    let mut messages: Vec<Value> = vec![];
    for m in request["messages"].as_array().into_iter().flatten() {
        match m["role"].as_str() {
            Some("assistant") => {
                let content = match m["raw"].as_array().filter(|_| m["raw_kind"] != "openai") {
                    Some(raw) if !raw.is_empty() => raw.clone(),
                    _ => {
                        let mut c = vec![];
                        if let Some(t) = m["text"].as_str().filter(|t| !t.is_empty()) {
                            c.push(json!({"type": "text", "text": t}));
                        }
                        for call in m["calls"].as_array().into_iter().flatten() {
                            c.push(json!({"type": "tool_use", "id": call["id"], "name": call["name"], "input": call.get("args").cloned().unwrap_or(json!({}))}));
                        }
                        c
                    }
                };
                // an answer that held nothing but the model's notes, which are gone
                if !content.is_empty() {
                    messages.push(json!({"role": "assistant", "content": content}));
                }
            }
            Some("tool") => {
                let block = json!({"type": "tool_result", "tool_use_id": m["id"], "content": m["text"].as_str().unwrap_or(""), "is_error": m["error"] == true});
                // every result of one turn goes back in one message
                match messages.last_mut().filter(|l| l["role"] == "user" && l["content"][0]["type"] == "tool_result") {
                    Some(last) => last["content"].as_array_mut().unwrap().push(block),
                    None => messages.push(json!({"role": "user", "content": [block]})),
                }
            }
            _ => messages.push(json!({"role": "user", "content": [{"type": "text", "text": m["text"].as_str().unwrap_or("")}]})),
        }
    }
    let mut body = json!({
        "model": request["model"], "max_tokens": request["max_tokens"].as_u64().unwrap_or(16000),
        "system": request["system"], "messages": messages,
        // the instructions and the conversation so far are read from the cache on the next step
        "cache_control": {"type": "ephemeral"},
    });
    let budget = match thinking_effort(request) {
        Some("low") => 2_000,
        Some("medium") => 8_000,
        Some("high") => 24_000,
        _ => 0,
    };
    if budget > 0 {
        let max = body["max_tokens"].as_u64().unwrap_or(16_000).max(budget + 8_000);
        body["max_tokens"] = json!(max);
        if adaptive_thinking(request["model"].as_str().unwrap_or("")) {
            body["thinking"] = json!({"type": "adaptive"});
            body["output_config"] = json!({"effort": request["effort"]});
        } else {
            body["thinking"] = json!({"type": "enabled", "budget_tokens": budget});
        }
    }
    let tools: Vec<Value> = request["tools"].as_array().into_iter().flatten().map(|t| json!({"name": t["name"], "description": t["description"], "input_schema": t["input_schema"]})).collect();
    if !tools.is_empty() {
        body["tools"] = json!(tools);
    }
    body
}

pub fn anthropic_reply(v: &Value) -> Result<Value, String> {
    let content = v["content"].as_array().cloned().unwrap_or_default();
    match v["stop_reason"].as_str() {
        Some("refusal") => return Err("the model declined this request".into()),
        Some("max_tokens") if content.iter().any(|b| b["type"] == "tool_use") => return Err("the model's answer was cut off in the middle of a tool call".into()),
        _ => {}
    }
    let text: Vec<&str> = content.iter().filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()).collect();
    let calls: Vec<Value> = content.iter().filter(|b| b["type"] == "tool_use").map(|b| json!({"id": b["id"], "name": b["name"], "args": b["input"]})).collect();
    let u = &v["usage"];
    let n = |k: &str| u[k].as_i64().unwrap_or(0);
    Ok(json!({
        "text": text.join("\n"), "calls": calls, "model": v["model"], "raw": content, "raw_kind": "anthropic",
        "usage": {"in": n("input_tokens") + n("cache_creation_input_tokens") + n("cache_read_input_tokens"), "out": n("output_tokens")},
    }))
}

/// Basewright's conversation as OpenAI chat completions, which most other
/// providers and local model servers also speak.
pub fn openai_body(request: &Value) -> Value {
    let mut messages = vec![json!({"role": "system", "content": request["system"]})];
    for m in request["messages"].as_array().into_iter().flatten() {
        match m["role"].as_str() {
            Some("assistant") => {
                let mut a = json!({"role": "assistant", "content": m["text"].as_str().filter(|t| !t.is_empty())});
                let calls: Vec<Value> = m["calls"].as_array().into_iter().flatten().map(|c| json!({"id": c["id"], "type": "function", "function": {"name": c["name"], "arguments": c.get("args").cloned().unwrap_or(json!({})).to_string()}})).collect();
                if !calls.is_empty() {
                    a["tool_calls"] = json!(calls);
                }
                messages.push(a);
            }
            Some("tool") => messages.push(json!({"role": "tool", "tool_call_id": m["id"], "content": m["text"].as_str().unwrap_or("")})),
            _ => messages.push(json!({"role": "user", "content": m["text"].as_str().unwrap_or("")})),
        }
    }
    let mut body = json!({"model": request["model"], "messages": messages});
    if let Some(effort) = thinking_effort(request) {
        body["reasoning_effort"] = json!(effort);
    }
    let tools: Vec<Value> = request["tools"].as_array().into_iter().flatten().map(|t| json!({"type": "function", "function": {"name": t["name"], "description": t["description"], "parameters": t["input_schema"]}})).collect();
    if !tools.is_empty() {
        body["tools"] = json!(tools);
    }
    body
}

pub fn openai_reply(v: &Value) -> Result<Value, String> {
    let choice = v["choices"].get(0).ok_or("the provider's answer had no choices")?;
    let m = &choice["message"];
    if let Some(r) = m["refusal"].as_str().filter(|r| !r.is_empty()) {
        return Err(format!("the model declined this request: {}", clip(r, 200)));
    }
    let mut calls = vec![];
    for c in m["tool_calls"].as_array().into_iter().flatten() {
        let raw = c["function"]["arguments"].as_str().unwrap_or("{}");
        let args: Value = serde_json::from_str(if raw.trim().is_empty() { "{}" } else { raw }).map_err(|_| "the model sent a tool call whose arguments were not valid JSON".to_string())?;
        calls.push(json!({"id": c["id"], "name": c["function"]["name"], "args": args}));
    }
    if choice["finish_reason"] == "length" && !calls.is_empty() {
        return Err("the model's answer was cut off in the middle of a tool call".into());
    }
    let n = |k: &str| v["usage"][k].as_i64().unwrap_or(0);
    Ok(json!({"text": m["content"].as_str().unwrap_or(""), "calls": calls, "model": v["model"], "raw_kind": "openai", "usage": {"in": n("prompt_tokens"), "out": n("completion_tokens")}}))
}


// ---- OpenAI Responses, with a person's own ChatGPT plan ------------------

/// This route takes function tools only inside a namespace.
const NAMESPACE: &str = "app";

pub fn responses_body(request: &Value) -> Value {
    let mut input = vec![];
    let message = |role: &str, kind: &str, text: &Value| json!({"type": "message", "role": role, "content": [{"type": kind, "text": text.as_str().unwrap_or("")}]});
    for m in request["messages"].as_array().into_iter().flatten() {
        match m["role"].as_str() {
            Some("assistant") => {
                if m["text"].as_str().is_some_and(|t| !t.is_empty()) {
                    input.push(message("assistant", "output_text", &m["text"]));
                }
                for c in m["calls"].as_array().into_iter().flatten() {
                    input.push(json!({"type": "function_call", "call_id": c["id"], "namespace": NAMESPACE, "name": c["name"], "arguments": c.get("args").cloned().unwrap_or(json!({})).to_string()}));
                }
            }
            Some("tool") => input.push(json!({"type": "function_call_output", "call_id": m["id"], "output": m["text"].as_str().unwrap_or("")})),
            _ => input.push(message("user", "input_text", &m["text"])),
        }
    }
    let mut body = json!({"model": request["model"], "instructions": request["system"], "input": input, "store": false, "stream": true});
    if let Some(effort) = thinking_effort(request) {
        body["reasoning"] = json!({"effort": effort});
    }
    let tools: Vec<Value> = request["tools"].as_array().into_iter().flatten().map(|t| json!({"type": "function", "name": t["name"], "description": t["description"], "parameters": t["input_schema"], "strict": false})).collect();
    if !tools.is_empty() {
        body["tools"] = json!([{"type": "namespace", "name": NAMESPACE, "description": "The tools of the app you work in.", "tools": tools}]);
    }
    body
}

/// The whole stream of events. Only `response.completed` is an answer.
pub fn responses_reply(stream: &str) -> Result<Value, String> {
    let (mut done, mut items) = (None, vec![]);
    for line in stream.lines() {
        let Some(event) = line.strip_prefix("data:").and_then(|d| serde_json::from_str::<Value>(d.trim()).ok()) else { continue };
        match event["type"].as_str() {
            Some("response.output_item.done") => items.push(event["item"].clone()),
            Some("response.completed") => done = Some(event["response"].clone()),
            Some("response.incomplete") => return Err("the model's answer was cut off".into()),
            Some("response.failed" | "error") => {
                let e = [&event["response"]["error"], &event["error"], &event].into_iter().find(|e| e["message"].is_string() || e["code"].is_string()).unwrap_or(&Value::Null);
                return Err(match e["code"].as_str() {
                    Some("subscription_sharing_usage_limit_exceeded") => "your ChatGPT plan has reached its limit for now. Try again later, or turn the plan off under Settings".into(),
                    Some("subscription_sharing_usage_unavailable") => "your ChatGPT plan can't be used here at the moment. Try again later, or turn the plan off under Settings".into(),
                    _ => format!("ChatGPT could not answer: {}", clip(e["message"].as_str().unwrap_or("no reason given"), 200)),
                });
            }
            _ => {}
        }
    }
    let done = done.ok_or("the answer from ChatGPT broke off")?;
    if let Some(output) = done["output"].as_array().filter(|o| !o.is_empty()) {
        items = output.clone();
    }
    let (mut text, mut calls) = (vec![], vec![]);
    for item in &items {
        match item["type"].as_str() {
            Some("message") => for part in item["content"].as_array().into_iter().flatten() {
                if let Some(why) = part["refusal"].as_str() {
                    return Err(format!("the model declined this request: {}", clip(why, 200)));
                }
                text.extend(part["text"].as_str());
            },
            Some("function_call") => {
                let raw = item["arguments"].as_str().filter(|a| !a.trim().is_empty()).unwrap_or("{}");
                let args: Value = serde_json::from_str(raw).map_err(|_| "the model sent a tool call whose arguments were not valid JSON".to_string())?;
                calls.push(json!({"id": item["call_id"], "name": item["name"], "args": args}));
            }
            _ => {}
        }
    }
    let n = |k: &str| done["usage"][k].as_i64().unwrap_or(0);
    Ok(json!({"text": text.join("\n"), "calls": calls, "model": done["model"], "plan": KIND, "usage": {"in": n("input_tokens"), "out": n("output_tokens"), "cost": 0.0}}))
}
