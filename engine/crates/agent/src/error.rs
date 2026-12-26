//! The agent's errors, and how they cross the seam as [`api::ApiError`] codes.

use api::error::ApiError;
pub use projection::convert::ts as timestamp;
use world::PersonId;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    World(#[from] world::Error),

    #[error(transparent)]
    Index(#[from] index::Error),

    #[error(transparent)]
    Folio(#[from] folio::Error),

    #[error("json: {0}")]
    Json(#[from] serde_json::Error),

    #[error("invalid or oversized picture")]
    InvalidImage,

    /// No persona in the corpus: such a person never gets a session, like a disabled one.
    #[error("person `{0}` has no persona")]
    NoPersona(PersonId),

    /// Quota band three. `release_at` is unix milliseconds.
    #[error("quota exhausted")]
    QuotaExhausted { release_at: Option<i64> },

    /// No chat role, or it names a profile that does not exist.
    #[error("no chat endpoint configured")]
    NoEndpoint,

    /// The selected account is being edited or was changed by another client.
    #[error("the endpoint settings are unavailable or changed; reopen the client")]
    EndpointChanged,

    /// The endpoint refused for now (HTTP 429). The posted message is kept, so asking
    /// again later works. `retry_after` is the endpoint's hint in seconds.
    #[error("{}", rate_limited_text(*.retry_after))]
    RateLimited { retry_after: Option<u64> },

    /// The endpoint answered with an error, or the stream broke. `detail` is the
    /// endpoint's own text; it never contains the key.
    #[error("endpoint: {detail}")]
    Endpoint { detail: String },

    /// The endpoint answered twice with canned boilerplate instead of a reply. What it
    /// said is in the diagnostics log.
    #[error("the model returned a canned reply twice")]
    Refused,

    /// The model call outlasted `timeout.*`; `after_secs` is the allowance that ran out.
    #[error("the endpoint did not answer within {after_secs} s")]
    TimedOut { after_secs: u64 },

    /// The endpoint refused a request that carried a picture. `detail` is its own text.
    #[error("the endpoint did not accept the picture: {detail}")]
    ImageRejected { detail: String },

    #[error("keychain: {0}")]
    Keychain(String),

    /// The configured endpoint speaks a protocol this build cannot render yet.
    #[error("{0} is not supported by this build")]
    Unsupported(&'static str),

    /// A forced tool choice on an endpoint that must not get one. The caller asks for the
    /// tool in its text and keeps `auto`.
    #[error("a forced tool choice is not allowed on this endpoint")]
    ForcedToolNotAllowed,

    /// A reply is being written in this channel; take-back waits for it.
    #[error("a turn is running in this channel")]
    Busy,

    /// A command or tool argument that cannot be honoured.
    #[error("invalid: {0}")]
    Invalid(String),

    /// A reply that cannot be written again; the field names the reason for the app.
    #[error("cannot write this reply again: {0}")]
    NotRegenerable(&'static str),
}

pub type Result<T> = std::result::Result<T, Error>;

impl From<model::Error> for Error {
    fn from(e: model::Error) -> Self {
        match e {
            model::Error::Keychain(d) => Error::Keychain(d),
            model::Error::Unsupported(what) => Error::Unsupported(what),
            model::Error::ForcedToolNotAllowed => Error::ForcedToolNotAllowed,
            model::Error::RateLimited { retry_after, .. } => Error::RateLimited { retry_after },
            // The endpoint's own text, as before.
            other => Error::Endpoint {
                detail: other.to_string(),
            },
        }
    }
}

fn rate_limited_text(retry_after: Option<u64>) -> String {
    let mut s = "the endpoint is rate limited; try again later".to_owned();
    if let Some(n) = retry_after {
        s.push_str(&format!(" (it asks for {n} s)"));
    }
    s
}

impl From<Error> for ApiError {
    fn from(e: Error) -> Self {
        match e {
            Error::World(e) => projection::convert::world_err(e),
            // Existing clients use the invalid-person field to select their explanation.
            Error::NoPersona(_) => ApiError::Invalid {
                field: "person".into(),
            },
            Error::InvalidImage => ApiError::Invalid {
                field: "image".into(),
            },
            Error::Invalid(_) => ApiError::Invalid {
                field: "request".into(),
            },
            Error::NotRegenerable(field) => ApiError::Invalid {
                field: field.into(),
            },
            Error::Busy => ApiError::Invalid {
                field: "busy".into(),
            },
            Error::QuotaExhausted { release_at } => ApiError::QuotaExhausted {
                release_at: timestamp(release_at.unwrap_or(0), 0),
            },
            Error::NoEndpoint => ApiError::NoEndpoint,
            Error::EndpointChanged => ApiError::Busy,
            Error::Unsupported(what) => ApiError::Endpoint {
                detail: format!("{what} is not supported by this build"),
            },
            // No code of its own: the UI shows the sentence under the endpoint error.
            e @ Error::RateLimited { .. } => ApiError::Endpoint {
                detail: e.to_string(),
            },
            e @ (Error::ImageRejected { .. } | Error::Refused | Error::TimedOut { .. }) => {
                ApiError::Endpoint {
                    detail: e.to_string(),
                }
            }
            Error::Endpoint { detail } => ApiError::Endpoint { detail },
            Error::ForcedToolNotAllowed => ApiError::Endpoint {
                detail: "a forced tool choice is not allowed on this endpoint".into(),
            },
            Error::Keychain(detail) => ApiError::Keychain { detail },
            other => ApiError::Io {
                detail: other.to_string(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_carry_the_offset() {
        assert_eq!(timestamp(0, 0).0, "1970-01-01T00:00:00+00:00");
        assert_eq!(timestamp(0, 480).0, "1970-01-01T08:00:00+08:00");
        assert_eq!(timestamp(0, -90).0, "1969-12-31T22:30:00-01:30");
    }

    #[test]
    fn llm_errors_keep_their_text() {
        let e: Error = model::Error::Http {
            status: 503,
            message: "slow down".into(),
        }
        .into();
        assert!(matches!(&e, Error::Endpoint { detail } if detail == "HTTP 503: slow down"));
        let e: Error = model::Error::RateLimited {
            retry_after: Some(90),
            message: "full".into(),
        }
        .into();
        assert_eq!(
            e.to_string(),
            "the endpoint is rate limited; try again later (it asks for 90 s)"
        );
        assert!(matches!(ApiError::from(e), ApiError::Endpoint { .. }));
        assert!(matches!(
            Error::from(model::Error::ForcedToolNotAllowed),
            Error::ForcedToolNotAllowed
        ));
    }

    #[test]
    fn codes() {
        let e: ApiError = Error::NoPersona(PersonId::from("x")).into();
        assert!(matches!(e, ApiError::Invalid { .. }));
        let e: ApiError = Error::World(world::Error::Disabled(PersonId::from("x"))).into();
        assert!(matches!(e, ApiError::Disabled { .. }));
    }
}
