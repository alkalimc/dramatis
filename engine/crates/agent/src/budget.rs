//! A last check on a copy of the outgoing request, including tool continuations.
//! Never edit the transcript, rewrite the static instructions or orphan a tool call.
use model::{Message, Part, Request, Role};
use serde_json::{Value, json};

pub(crate) fn clip(text: &str, budget: usize) -> String {
    if text.len() <= budget {
        return text.to_owned();
    }
    let Some(room) = budget.checked_sub('…'.len_utf8()) else {
        return String::new();
    };
    let head = text.floor_char_boundary(room / 2);
    let end = text.ceil_char_boundary(text.len() - (room - head));
    format!("{}…{}", &text[..head], &text[end..])
}

/// Keep valid JSON and the requested id when a read exceeds its share.
/// Leave neighbours out before shortening the requested passage.
pub(crate) fn tool_text(text: &str, bytes: usize) -> String {
    if text.len() <= bytes {
        return text.to_owned();
    }
    if let Ok(mut doc) = serde_json::from_str::<Value>(text)
        && doc["type"] == "get_chunk"
    {
        let id = doc["id"].clone();
        if let Some(rows) = doc["results"].as_array_mut() {
            rows.retain(|r| r["id"] == id);
        }
        doc["truncated"] = json!(true);
        let mut reduced = doc.to_string();
        if reduced.len() <= bytes {
            return reduced;
        }
        if let Some(body) = doc
            .get_mut("results")
            .and_then(|rows| rows.get_mut(0))
            .and_then(|row| row.get_mut("text"))
            .map(Value::take)
            && let Some(body) = body.as_str()
        {
            let left = bytes.saturating_sub(doc.to_string().len() + 24);
            doc["results"][0]["text"] = Value::String(clip(body, left));
            doc["results"][0]["truncated"] = json!(true);
            reduced = doc.to_string();
            if reduced.len() <= bytes {
                return reduced;
            }
        }
    }
    // Other tools return different schemas. Keep a clearly marked excerpt.
    let mut size = bytes.saturating_sub(48);
    loop {
        let summary = json!({"truncated":true,"excerpt":clip(text,size)}).to_string();
        if summary.len() <= bytes || size == 0 {
            return summary;
        }
        size /= 2;
    }
}

fn message_size(message: &Message) -> usize {
    let mut bytes = 16;
    for part in &message.parts {
        bytes += match part {
            Part::Text(s) => s.len(),
            Part::Image { .. } => 3072,
            Part::ToolCall {
                id,
                name,
                args_json,
            } => id.len() + name.len() + args_json.len() + 40,
            Part::ToolResult {
                call_id, content, ..
            } => call_id.len() + content.len() + 24,
            Part::Native(block) => block.to_string().len(),
        };
    }
    bytes
}

/// Drop complete older exchanges first. A retry after a provider size error
/// retains only the live exchange. Native blocks and tool arguments stay intact.
pub(crate) fn fit(req: &mut Request, bytes: usize, retry: bool, wrapup: bool) -> bool {
    let fixed = req.system.iter().map(|b| b.text.len() + 16).sum::<usize>()
        + req
            .tools
            .iter()
            .map(|t| t.name.len() + t.description.len() + t.schema.to_string().len() + 48)
            .sum::<usize>()
        + req
            .output_schema
            .as_ref()
            .map_or(0, |s| s.to_string().len());
    let available = bytes.saturating_sub(fixed);
    let mut used = req.messages.iter().map(message_size).sum::<usize>();
    if used <= available && !retry {
        return false;
    }
    let mut start = 0;
    // Keep the exchange before the final summary instruction.
    let end = req.messages.len().saturating_sub(usize::from(wrapup));
    for (i, m) in req.messages[..end].iter().enumerate().skip(1) {
        if m.role == Role::User && (used > available || retry) {
            used -= req.messages[start..i]
                .iter()
                .map(message_size)
                .sum::<usize>();
            start = i;
        }
    }
    if start > 0 && !wrapup {
        let (old, live) = req.messages.split_at_mut(start);
        if let Some(question) = live.iter_mut().rev().find(|m| m.role == Role::User) {
            restore_references(old, question);
            used = live.iter().map(message_size).sum();
        }
    }
    req.messages.drain(..start);
    let mut changed = start > 0;
    let target = if retry && !changed {
        available.min(used / 2)
    } else {
        available
    };
    if used > target {
        // Keep the latest question until after the largest tool text. If
        // instructions alone exceed the estimate, keep a minimal live turn.
        let mut parts = Vec::new();
        for m in &mut req.messages {
            for part in &mut m.parts {
                match part {
                    Part::Text(text) => parts.push((m.role == Role::User, false, text)),
                    Part::ToolResult { content, .. } => parts.push((false, true, content)),
                    _ => {}
                }
            }
        }
        parts.sort_by_key(|(question, _, text)| (*question, std::cmp::Reverse(text.len())));
        for (question, tool, text) in parts {
            let min = if question { 512 } else { 128 };
            let keep = text
                .len()
                .saturating_sub(used.saturating_sub(target))
                .max(min);
            if keep < text.len() {
                used -= text.len();
                *text = if tool {
                    tool_text(text, keep)
                } else {
                    clip(text, keep)
                };
                used += text.len();
                changed = true;
            }
            if used <= target {
                break;
            }
        }
    }
    changed
}

/// A repeat may point into a discarded exchange. Restore a bounded copy
/// of the passage in this projection only.
fn restore_references(old: &[Message], question: &mut Message) {
    let Some(Part::Text(line)) = question.parts.first_mut() else {
        return;
    };
    let Some((_, attached)) = line.rsplit_once("\n\n[#msg") else {
        return;
    };
    let mut excerpts = Vec::new();
    for reference in attached
        .lines()
        .filter(|s| s.starts_with("[#") && s.ends_with(']'))
        .take(3)
    {
        let source = old
            .iter()
            .rev()
            .filter(|m| m.role == Role::User)
            .flat_map(crate::request::harness_texts)
            .filter_map(|s| s.rsplit_once("\n\n[#msg").map(|(_, a)| a))
            .flat_map(|s| s.split("\n\n"))
            .find(|block| {
                block.lines().any(|line| line.starts_with(reference))
                    && block.len() > reference.len()
            });
        if let Some(block) = source {
            excerpts.push(clip(block, 1200));
        }
    }
    for excerpt in excerpts {
        line.push_str("\n\n");
        line.push_str(&excerpt);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restore_a_reference_after_an_intervening_topic() {
        let mut request = Request {
            system: vec![],
            tools: vec![],
            tool_choice: model::ToolChoice::Auto,
            effort: None,
            max_output: None,
            cache_key: None,
            output_schema: None,
            messages: vec![
                Message::user("tea\n\n[#msg1]\n\nSource\n[#tea] Label\nat dawn"),
                Message::assistant(vec![Part::Text("A".repeat(2000))]),
                Message::user("rain\n\n[#msg2]"),
                Message::assistant(vec![Part::Text("Still raining.".into())]),
                Message::user("tea again\n\n[#msg3]\n\n[#tea]"),
            ],
        };
        assert!(fit(&mut request, 1200, false, false));
        assert_eq!(request.messages.len(), 3);
        let last = request.messages.last().unwrap();
        assert!(crate::request::harness_texts(last).any(|t| t.contains("at dawn")));
    }
}
