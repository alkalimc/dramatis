//! Only a complete assistant envelope can request an action.
//! Never parse a user message, retrieved passage or tool result as a call.
use crate::{assemble, text::Wording, wrapup_json};
use api::tools::ToolSpec;
use model::{Part, Request, Response, Role, SystemBlock, ToolChoice};
use serde_json::{Value, json};

fn history(req: &mut Request) {
    req.messages.retain_mut(|m| {
        if m.role == Role::Tool {
            m.role = Role::User;
        }
        m.parts.retain_mut(|part| {
            let text = match part {
                Part::ToolCall {
                    name, args_json, ..
                } => {
                    let args = serde_json::from_str::<Value>(args_json).unwrap_or(Value::Null);
                    format!("action\n{}", json!({"name": name, "arguments":args}))
                }
                Part::ToolResult {
                    call_id,
                    content,
                    is_error,
                } => {
                    let result = serde_json::from_str::<Value>(content)
                        .ok()
                        .filter(|value| value.is_object())
                        .unwrap_or_else(|| Value::String(content.clone()));
                    format!(
                        "tool_result\n{}",
                        json!({"id":call_id,"error":is_error,"result":result})
                    )
                }
                Part::Native(_) => return false,
                _ => return true,
            };
            *part = Part::Text(text);
            true
        });
        !m.parts.is_empty()
    });
}

pub(super) fn prepare(req: &mut Request, w: &Wording, wrapup: bool) {
    history(req);
    let last = matches!(req.tool_choice, ToolChoice::None | ToolChoice::PreferNone);
    req.tool_choice = ToolChoice::Auto;
    let tools = std::mem::take(&mut req.tools);
    // A text-only endpoint need not implement structured outputs either.
    req.output_schema = None;
    if wrapup || tools.is_empty() {
        return;
    }
    let mut text = w.get("harness.tools.text").to_owned();
    for t in tools.iter().filter(|t| t.name != "wrapup") {
        let args = wrapup_json::example(&t.schema);
        let mut hints = Vec::new();
        if let Some(properties) = t.schema["properties"].as_object() {
            for (key, spec) in properties {
                if let (Some(min), Some(max)) = (spec.get("minimum"), spec.get("maximum")) {
                    hints.push(format!("{key}=integer({min}..{max})"));
                }
            }
        }
        let hints = hints.join(" ");
        let required = t
            .schema
            .get("required")
            .cloned()
            .unwrap_or_else(|| json!([]));
        text.push_str(&format!(
            "\n{} {} required={required} {hints} — {}",
            t.name, args, t.description
        ));
    }
    req.system.push(SystemBlock {
        text,
        cache_mark: false,
    });
    if last {
        req.messages
            .push(model::Message::user(w.get("harness.tools.finish")));
    }
}

pub(super) fn decode(reply: &mut Response, offered: &[ToolSpec], seq: usize, last: bool) -> bool {
    if reply.tool_calls().next().is_some() {
        return false;
    }
    let raw = reply.text();
    let is_marker = |line: &str| {
        let l = line.trim().trim_start_matches('`');
        l.starts_with("tool_call") || l == "action" || l.starts_with("action {")
    };
    if !raw.lines().any(is_marker) {
        return true;
    }
    // Accept the old marker when continuing an existing log. The primary
    // spelling avoids proxies trying to intercept an ordinary text reply.
    let normalized = raw.trim().replacen(
        "action",
        "tool_call",
        usize::from(
            raw.trim_start()
                .trim_start_matches('`')
                .starts_with("action"),
        ),
    );
    let Some((name, args_json, lead)) = assemble::text_call(&normalized) else {
        return false;
    };
    if last || !lead.is_empty() || name == "wrapup" || !offered.iter().any(|t| t.name == name) {
        return false;
    }
    reply.parts = vec![Part::ToolCall {
        id: format!("text_call_{seq}"),
        name,
        args_json,
    }];
    true
}
