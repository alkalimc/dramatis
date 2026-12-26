//! Contract between the lists of offered tools and argument parsers.
use api::tools::{Descriptions, host_tools, shared_tools};

#[test]
fn every_parsed_name_is_offered() {
    let none = Descriptions::new();
    let shared: Vec<_> = shared_tools(&none).into_iter().map(|t| t.name).collect();
    let host: Vec<_> = host_tools(&none).into_iter().map(|t| t.name).collect();
    assert_eq!(
        shared,
        ["search", "get_chunk", "request_join", "wrapup", "ask_host"]
    );
    assert_eq!(
        host,
        [
            "digest",
            "find_people",
            "create_group",
            "set_mode",
            "search",
            "get_chunk",
            "remember",
            "list_channels",
            "promise",
            "recent",
            "post",
            "birthdays"
        ]
    );
    for name in &shared {
        // Names parse; argument errors are fine here, unknown names are not.
        assert!(!matches!(
            api::tools::SharedCall::parse(name, "{}"),
            Err(api::tools::CallError::Unknown(_))
        ));
    }
    for name in &host {
        assert!(!matches!(
            api::tools::HostCall::parse(name, "{}"),
            Err(api::tools::CallError::Unknown(_))
        ));
    }
}
