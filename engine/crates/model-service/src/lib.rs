//! Model and network services shared by both hosts. The protocol client accepts a
//! transport, while this crate owns HTTP, live proxy changes and the system keychain.

mod http;
mod keychain;
mod ports;

use std::sync::Arc;

use api::ApiResult;
use api::port::{KeyStore, LlmPort, NetPort};
use api::views::NetworkSetting;
use llm::{Llm, Retry, Transport};
use ports::{Keys, Models, Net, http_for};

pub use http::Http;

/// Both model calls and ordinary downloads share the same transport. The application
/// manages keys through [`api::port::KeyStore`]. Sessions and settings use the same
/// [`model::Client`].
pub struct Services {
    pub client: model::Client,
    pub llm: Arc<dyn LlmPort>,
    pub keys: Arc<dyn KeyStore>,
    pub net: Arc<dyn NetPort>,
}

/// Use the saved connection settings for system HTTP. An injected transport handles
/// its own connections and needs no system network configuration.
pub fn connect(
    transport: Option<Arc<dyn Transport>>,
    network: &NetworkSetting,
) -> ApiResult<Services> {
    // A desktop process can replace its runtime when changing corpus. No
    // credential from the previous runtime should survive that transition.
    let keys = Arc::new(Keys(keychain::Cached::new(keychain::System)));
    let net = Arc::new(match transport {
        Some(t) => Net::External(t),
        None => Net::Http(Arc::new(http_for(network, &keys)?), keys.clone()),
    });
    let client = model::Client::new(Llm::new(net.transport(), Retry::default()), keys.clone());
    let llm = Arc::new(Models {
        client: client.clone(),
    });
    Ok(Services {
        client,
        llm,
        keys,
        net,
    })
}
