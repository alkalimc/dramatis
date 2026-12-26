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

impl Services {
    fn assemble<S: keychain::Store + 'static>(net: Net, keys: Arc<Keys<S>>) -> Self {
        let client = model::Client::new(Llm::new(net.transport(), Retry::default()), keys.clone());
        let llm = Arc::new(Models {
            client: client.clone(),
        });
        Self {
            client,
            llm,
            keys,
            net: Arc::new(net),
        }
    }

    /// One isolated store is shared by the settings editor, speech and turns.
    /// An injected transport cannot accidentally access the system keychain.
    pub fn isolated(transport: Arc<dyn Transport>) -> Self {
        let keys = Keys(keychain::Cached::new(keychain::Memory::default()));
        Self::assemble(Net::External(transport), Arc::new(keys))
    }
}

/// Use the saved network and OS credentials. A custom HTTP transport (for
/// instance the optional real endpoint smoke test) owns its own networking.
pub fn connect(
    transport: Option<Arc<dyn Transport>>,
    network: &NetworkSetting,
) -> ApiResult<Services> {
    let keys = Arc::new(Keys(keychain::Cached::new(keychain::System)));
    let net = match transport {
        Some(t) => Net::External(t),
        None => Net::Http(Arc::new(http_for(network, &keys)?), keys.clone()),
    };
    Ok(Services::assemble(net, keys))
}
