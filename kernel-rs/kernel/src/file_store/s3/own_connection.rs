use std::{sync::LazyLock, time::Duration};

use aws_smithy_runtime_api::client::{
    http::{HttpClient, HttpConnector, HttpConnectorFuture, HttpConnectorSettings, SharedHttpConnector},
    orchestrator::{HttpRequest, HttpResponse},
    result::ConnectorError,
    runtime_components::RuntimeComponents,
};
use aws_smithy_types::body::SdkBody;
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::{
    client::legacy::{Client, connect::HttpConnector as TcpConnector},
    rt::{TokioExecutor, TokioTimer},
};
use rustls::{ClientConfig, RootCertStore};

static TLS: LazyLock<ClientConfig> = LazyLock::new(|| {
    let mut roots = RootCertStore::empty();
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    ClientConfig::builder_with_provider(rustls::crypto::ring::default_provider().into())
        .with_safe_default_protocol_versions()
        .expect("ring supports the default TLS versions")
        .with_root_certificates(roots)
        .with_no_client_auth()
});

#[derive(Clone, Debug)]
pub(super) struct OwnConnectionPerRequest {
    http1: Client<HttpsConnector<TcpConnector>, SdkBody>,
}

impl OwnConnectionPerRequest {
    pub(super) fn new(connect_timeout: Duration) -> Self {
        let mut tcp = TcpConnector::new();
        tcp.enforce_http(false);
        tcp.set_nodelay(true);
        tcp.set_connect_timeout(Some(connect_timeout));
        let connector = HttpsConnectorBuilder::new().with_tls_config(TLS.clone()).https_or_http().enable_http1().wrap_connector(tcp);
        Self { http1: Client::builder(TokioExecutor::new()).pool_timer(TokioTimer::new()).build(connector) }
    }
}

impl HttpClient for OwnConnectionPerRequest {
    fn http_connector(&self, settings: &HttpConnectorSettings, _: &RuntimeComponents) -> SharedHttpConnector {
        SharedHttpConnector::new(Http1Connector { http1: self.http1.clone(), headers_timeout: settings.read_timeout() })
    }
}

#[derive(Debug)]
struct Http1Connector {
    http1: Client<HttpsConnector<TcpConnector>, SdkBody>,
    headers_timeout: Option<Duration>,
}

impl HttpConnector for Http1Connector {
    fn call(&self, request: HttpRequest) -> HttpConnectorFuture {
        let http1 = self.http1.clone();
        let headers_timeout = self.headers_timeout.unwrap_or(Duration::MAX);
        HttpConnectorFuture::new(async move {
            let request = request.try_into_http1x().map_err(|failure| ConnectorError::user(failure.into()))?;
            let response = tokio::time::timeout(headers_timeout, http1.request(request)).await
                .map_err(|elapsed| ConnectorError::timeout(elapsed.into()))?
                .map_err(|failure| ConnectorError::io(failure.into()))?;
            HttpResponse::try_from(response.map(SdkBody::from_body_1_x))
                .map_err(|failure| ConnectorError::other(failure.into(), None))
        })
    }
}
