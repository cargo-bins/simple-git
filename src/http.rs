use std::sync::{Arc, Mutex};

use gix::{
    bstr::BStr,
    protocol::transport::client::blocking_io::{http, Transport},
    remote::{Connection, Direction},
};
use reqwest::blocking::ClientBuilder;

/// Changes the HTTP client used for an HTTP(S) remote, e.g. to give it a
/// proxy or a root certificate.
///
/// gix's reqwest backend takes none of these from the git configuration
/// (`http.proxy`, `http.sslCAInfo`, ...).
pub type ConfigureHttpClient = Arc<dyn Fn(ClientBuilder) -> ClientBuilder + Send + Sync>;

pub(crate) fn configure_connection(
    connection: &mut Connection<'_, '_, '_, Box<dyn Transport + Send>>,
    configure_http: &ConfigureHttpClient,
) -> Result<(), gix::Error> {
    let remote = connection.remote();
    let Some(url) = remote.url(Direction::Fetch) else {
        return Ok(());
    };
    // What gix uses by default, from the git configuration. `None` for a
    // remote that is not an HTTP(S) one.
    let Some(mut options) = remote.repo().transport_options(
        BStr::new(&url.to_bstring()),
        remote.name().map(|name| name.as_bstr()),
    )?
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
