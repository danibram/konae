use std::{sync::LazyLock, time::Duration};

use aws_smithy_runtime_api::client::{
    http::{HttpClient, HttpConnector, HttpConnectorFuture, HttpConnectorSettings, SharedHttpConnector},
    orchestrator::{HttpRequest, HttpResponse},
    result::ConnectorError,
    runtime_components::RuntimeComponents,
};
use aws_smithy_types::body::SdkBody;
use axum::http::Uri;
use hyper_rustls::{HttpsConnectorBuilder, MaybeHttpsStream};
use hyper_util::{
    client::legacy::{
        Client,
        connect::{HttpConnector as TcpConnector, capture_connection},
    },
    rt::{TokioExecutor, TokioIo, TokioTimer},
};
use rustls::{ClientConfig, RootCertStore};
use tokio::net::TcpStream;
use tower::{BoxError, timeout::Timeout, util::BoxCloneSyncService};

const IDLE_CONNECTIONS: usize = 16;

type Http1Client = Client<BoxCloneSyncService<Uri, MaybeHttpsStream<TokioIo<TcpStream>>, BoxError>, SdkBody>;

static TLS: LazyLock<ClientConfig> = LazyLock::new(|| {
    let mut roots = RootCertStore::empty();
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    ClientConfig::builder_with_provider(rustls::crypto::aws_lc_rs::default_provider().into())
        .with_safe_default_protocol_versions()
        .expect("aws-lc supports the default TLS versions")
        .with_root_certificates(roots)
        .with_no_client_auth()
});

#[derive(Clone, Debug)]
pub(super) struct OwnConnectionPerRequest {
    http1: Http1Client,
}

impl OwnConnectionPerRequest {
    pub(super) fn new(connect_timeout: Duration) -> Self {
        let mut tcp = TcpConnector::new();
        tcp.enforce_http(false);
        tcp.set_nodelay(true);
        let https = HttpsConnectorBuilder::new()
            .with_tls_config(TLS.clone())
            .https_or_http()
            .enable_http1()
            .wrap_connector(tcp);
        let connector = BoxCloneSyncService::new(Timeout::new(https, connect_timeout));
        let http1 = Client::builder(TokioExecutor::new())
            .pool_timer(TokioTimer::new())
            .pool_max_idle_per_host(IDLE_CONNECTIONS)
            .build(connector);
        Self { http1 }
    }
}

impl HttpClient for OwnConnectionPerRequest {
    fn http_connector(&self, settings: &HttpConnectorSettings, _: &RuntimeComponents) -> SharedHttpConnector {
        SharedHttpConnector::new(Http1Connector { http1: self.http1.clone(), headers_timeout: settings.read_timeout() })
    }
}

#[derive(Debug)]
struct Http1Connector {
    http1: Http1Client,
    headers_timeout: Option<Duration>,
}

impl HttpConnector for Http1Connector {
    fn call(&self, request: HttpRequest) -> HttpConnectorFuture {
        let http1 = self.http1.clone();
        let headers_timeout = self.headers_timeout.unwrap_or(Duration::MAX);
        HttpConnectorFuture::new(async move {
            let mut request = request.try_into_http1x().map_err(|failure| ConnectorError::user(failure.into()))?;
            let connection = capture_connection(&mut request);
            let response = tokio::time::timeout(headers_timeout, http1.request(request))
                .await
                .map_err(|elapsed| ConnectorError::timeout(elapsed.into()))?
                .map_err(|failure| ConnectorError::io(failure.into()))?;
            if response.status().is_server_error() {
                connection.connection_metadata().as_ref().inspect(|used| used.poison());
            }
            HttpResponse::try_from(response.map(SdkBody::from_body_1_x))
                .map_err(|failure| ConnectorError::other(failure.into(), None))
        })
    }
}
