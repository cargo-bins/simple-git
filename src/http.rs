use std::sync::{Arc, Mutex};

use gix::{
    bstr::ByteSlice,
    protocol::transport::client::{
        blocking_io::{http, Transport},
        TransportWithoutIO,
    },
    remote::Connection,
};
use reqwest::blocking::ClientBuilder;

/// Changes the HTTP client used for an HTTP(S) remote, e.g. to give it a
/// proxy or a root certificate.
///
/// gix's reqwest backend takes none of these from the git configuration
/// (`http.proxy`, `http.sslCAInfo`, ...).
///
/// gix sets the redirect policy and the `User-Agent` itself, so changing
/// these has no effect. It is called on a thread of gix, where a panic would
/// panic the caller too, so do what can fail before making it, e.g. loading a
/// certificate.
pub type ConfigureHttpClient = Arc<dyn Fn(ClientBuilder) -> ClientBuilder + Send + Sync>;

pub(crate) fn configure_connection(
    connection: &mut Connection<'_, '_, '_, Box<dyn Transport + Send>>,
    configure_http: &ConfigureHttpClient,
) -> Result<(), gix::Error> {
    let url = connection.transport_mut().to_url().into_owned();
    let remote = connection.remote();
    // What gix uses by default, from the git configuration. `None` for a
    // remote that is not an HTTP(S) one.
    let Some(mut options) = remote
        .repo()
        .transport_options(url.as_bstr(), remote.name().map(|name| name.as_bstr()))?
    else {
        return Ok(());
    };

    if let Some(options) = options.downcast_mut::<http::Options>() {
        let configure_http = configure_http.clone();
        options.backend = Some(Arc::new(Mutex::new(http::reqwest::Options {
            configure_client: Some(Box::new(move |builder| Ok(configure_http(builder)))),
            ..Default::default()
        })));
    }
    connection.set_transport_options(options);

    Ok(())
}
