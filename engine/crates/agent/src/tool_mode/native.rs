//! The wire renderer handles each provider's native tool list, calls and results.
//! Never interpret examples in the model's prose as executable calls.
use model::{Part, Request, Response, ToolChoice};
pub(super) fn prepare(req: &mut Request) {
    if req.tools.is_empty() {
        req.tool_choice = ToolChoice::Auto;
    }
}
pub(super) fn decode(reply: &mut Response, last: bool) -> bool {
    if last && reply.tool_calls().next().is_some() {
        reply.parts.retain(|p| !matches!(p, Part::ToolCall { .. }));
        return !reply.text().trim().is_empty();
    }
    true
}
