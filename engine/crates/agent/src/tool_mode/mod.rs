//! One canonical log and dispatcher. A model's transport is chosen at request
//! time, so switching endpoint never strands an old tool call or result.
mod native;
mod text;

use crate::text::Wording;
use api::tools::ToolSpec;
use model::{Request, Response};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Native,
    Text,
}

impl Mode {
    pub(crate) fn for_model(model: &api::endpoints::Model) -> Self {
        if model.emulated_tools() {
            Self::Text
        } else {
            Self::Native
        }
    }
    pub(crate) fn prepare(self, req: &mut Request, wording: &Wording, wrapup: bool) {
        match self {
            Self::Native => native::prepare(req),
            Self::Text => text::prepare(req, wording, wrapup),
        }
    }
    /// An invalid envelope requests a correction, never a side effect.
    pub(crate) fn decode(
        self,
        reply: &mut Response,
        offered: &[ToolSpec],
        seq: usize,
        last: bool,
    ) -> bool {
        match self {
            Self::Native => native::decode(reply, last),
            Self::Text => text::decode(reply, offered, seq, last),
        }
    }
}
