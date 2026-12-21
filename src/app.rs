use hubuum_client::client::sync::IssuedSessionCleanup;
use hubuum_client::AuthenticationInteractionId;
use std::error::Error as StdError;
use std::fs::read_to_string;
use std::fs::File;
use std::io::{self, IsTerminal, Read};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use crate::diagnostics::{self, client_call, spawn_blocking};
use clap::ArgMatches;
use hubuum_client::{
    blocking::Client as BlockingClient, ApiError, Authenticated, AuthenticationBrowserOrigin,
    AuthenticationInteractionRequest, AuthenticationNext, AuthenticationProviderId, BaseUrl,
    Credentials, SessionClientId, Token, Unauthenticated,
};
use log::debug;
use rpassword::prompt_password;
use tracing_subscriber::fmt as tracing_fmt;
use tracing_subscriber::prelude::*;
use tracing_subscriber::EnvFilter;

use crate::authentication::InteractionDriver;
use crate::catalog::CatalogStore;
use crate::cli::{get_cli_config_path, update_config_from_cli};
use crate::config::{
    get_config, get_config_state, init_config, init_config_state, inspect_config_state,
    load_config, update_runtime_server_port, AppConfig, ConfigSource, ServerConfig,
};
use crate::defaults::Defaults;
use crate::errors::AppError;
use crate::files::{data_root_dir, get_log_file, get_token_from_tokenfile};
use crate::models::SessionStorage;
use crate::repl::SharedReplState;
use crate::services::AppServices;
use crate::theme::{paint, ThemeRole};
use hubuum_session::{SessionCache, SessionIdentity, SessionOptions};

const SERVER_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub struct AppRuntime {
    pub config: Arc<AppConfig>,
    pub services: Arc<AppServices>,
    pub catalog: Arc<CatalogStore>,
}

pub fn init_logging() -> Result<(), AppError> {
    let file = get_log_file()?;
    let file = File::create(file)?;
    tracing_subscriber::registry()
        .with(diagnostics::layer())
        .with(
            tracing_fmt::layer()
                .with_writer(file)
                .with_filter(EnvFilter::from_default_env()),
        )
        .init();
    Ok(())
}

pub fn load_app_config(matches: &ArgMatches) -> Result<Arc<AppConfig>, AppError> {
    let cli_config_path = get_cli_config_path(matches);
    let mut config = load_config(cli_config_path)?;
    update_config_from_cli(&mut config, matches);
    config.server.validate_authentication()?;
    init_config_state(inspect_config_state(
        &config,
        get_cli_config_path(matches),
        matches,
    ))?;
    init_config(config.clone())?;
    Ok(Arc::new(config))
}

pub struct LoginSession {
    config: Arc<AppConfig>,
    client: Arc<BlockingClient<Authenticated>>,
}

impl LoginSession {
    pub fn into_parts(self) -> (Arc<AppConfig>, Arc<BlockingClient<Authenticated>>) {
        (self.config, self.client)
    }
}

pub async fn login(config: Arc<AppConfig>) -> Result<LoginSession, AppError> {
    let ports = ServerPorts::from_config(&config);
    let session = login_with_cached_token(config, CachedToken::Allow, ports).await?;
    init_config(session.config.clone())?;
    update_runtime_server_port(session.config.server.port)?;
    Ok(session)
}

pub async fn reauthenticate(
    config: Arc<AppConfig>,
) -> Result<Arc<BlockingClient<Authenticated>>, AppError> {
    let port = config.server.port;
    login_with_cached_token(config, CachedToken::Skip, ServerPorts::configured(port))
        .await
        .map(|session| session.client)
}

#[derive(Debug, Clone, Copy)]
enum CachedToken {
    Allow,
    Skip,
}

async fn login_with_cached_token(
    config: Arc<AppConfig>,
    cached_token: CachedToken,
    ports: ServerPorts,
) -> Result<LoginSession, AppError> {
    spawn_blocking(move || {
        let config = reachable_server_config_on_ports(config, &ports)?;
        let client = build_client(&config)?;

        let client = authenticate(&client, &config.server, cached_token)?;

        Ok(LoginSession {
            config,
            client: Arc::new(client),
        })
    })
    .await
    .map_err(|err| AppError::CommandExecutionError(err.to_string()))?
}

pub(crate) fn reachable_server_config(config: Arc<AppConfig>) -> Result<Arc<AppConfig>, AppError> {
    let ports = ServerPorts::from_config(&config);
    reachable_server_config_on_ports(config, &ports)
}

fn reachable_server_config_on_ports(
    config: Arc<AppConfig>,
    ports: &ServerPorts,
) -> Result<Arc<AppConfig>, AppError> {
    try_server_configs(config, ports, probe_server).map(|(config, ())| config)
}

pub(crate) fn request_with_server_port_fallback<T>(
    config: Arc<AppConfig>,
    mut request: impl FnMut(&AppConfig) -> Result<T, AppError>,
) -> Result<T, AppError> {
    let ports = ServerPorts::from_config(&config);
    try_server_configs(config, &ports, |candidate| {
        request(candidate).map_err(|error| error.to_string())
    })
    .map(|(_, response)| response)
}

fn server_base_url(config: &AppConfig, port: u16) -> Result<BaseUrl, AppError> {
    let baseurl = BaseUrl::from_str(&format!(
        "{}://{}:{port}",
        config.server.protocol, config.server.hostname
    ))?;
    Ok(baseurl)
}

pub(crate) fn build_client(
    config: &AppConfig,
) -> Result<BlockingClient<Unauthenticated>, AppError> {
    build_client_with_timeout(config, None)
}

pub(crate) fn discovery_client(
    config: &AppConfig,
) -> Result<BlockingClient<Unauthenticated>, AppError> {
    build_client_with_timeout(config, Some(SERVER_PROBE_TIMEOUT))
}

fn build_client_with_timeout(
    config: &AppConfig,
    timeout: Option<Duration>,
) -> Result<BlockingClient<Unauthenticated>, AppError> {
    let baseurl = server_base_url(config, config.server.port)?;
    let mut builder = BlockingClient::builder(baseurl)
        .with_http_client(server_http_client(&config.server, timeout)?)
        .validate_certs(config.server.ssl_validation)
        .max_response_body_bytes(config.server.max_response_body_bytes.get())
        .user_agent(format!("hubuum-cli/{}", crate::build_info::VERSION));
    if let Some(timeout) = timeout {
        builder = builder.timeout(timeout);
    }
    if let Some(origin) = &config.server.browser_origin {
        builder = builder.authentication_browser_origin(AuthenticationBrowserOrigin::new(origin)?);
    }
    builder.build().map_err(AppError::from)
}

fn server_http_client(
    config: &ServerConfig,
    timeout: Option<Duration>,
) -> Result<reqwest::blocking::Client, AppError> {
    let mut builder = reqwest::blocking::Client::builder()
        .danger_accept_invalid_certs(!config.ssl_validation)
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(format!("hubuum-cli/{}", crate::build_info::VERSION));
    if let Some(timeout) = timeout {
        builder = builder.timeout(timeout);
    }
    if let Some(path) = &config.ca_file {
        let mut pem = Vec::new();
        File::open(path)?.take(1_048_577).read_to_end(&mut pem)?;
        if pem.len() > 1_048_576 {
            return Err(AppError::InvalidOption("Root CA file exceeds 1 MiB".into()));
        }
        let certificate = reqwest::Certificate::from_pem(&pem).map_err(|_| {
            AppError::InvalidOption("Root CA file must contain a PEM certificate".into())
        })?;
        builder = builder.add_root_certificate(certificate);
    }
    builder
        .build()
        .map_err(|error| ApiError::from(error).into())
}

fn prompt_login_password(message: String) -> io::Result<String> {
    if !io::stdin().is_terminal() {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied,
            "interactive_login_required: supply a saved session, protected credential configuration or token file"));
    }
    prompt_password(message)
}

fn probe_server(config: &AppConfig) -> Result<(), String> {
    let baseurl = server_base_url(config, config.server.port).map_err(|error| error.to_string())?;
    let url = format!("{}healthz", baseurl.as_str());
    let client = server_http_client(&config.server, Some(SERVER_PROBE_TIMEOUT))
        .map_err(|error| error.to_string())?;
    let response = client
        .get(url)
        .send()
        .map_err(|error| error_chain(&error))?;
    if response.status().is_success() {
        Ok(())
    } else {
        Err(format!("health probe returned HTTP {}", response.status()))
    }
}

fn error_chain(error: &dyn StdError) -> String {
    let mut messages = vec![error.to_string()];
    let mut source = error.source();
    while let Some(error) = source {
        let message = error.to_string();
        if messages.last() != Some(&message) {
            messages.push(message);
        }
        source = error.source();
    }
    messages.join(": ")
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ServerPorts(Vec<u16>);

impl ServerPorts {
    fn from_config(config: &AppConfig) -> Self {
        let uses_default = config.server.port == Defaults::SERVER_PORT
            && get_config_state()
                .entry("server.port")
                .is_some_and(|entry| entry.source == ConfigSource::Default);
        if uses_default {
            Self::defaults()
        } else {
            Self::configured(config.server.port)
        }
    }

    fn defaults() -> Self {
        Self(Defaults::SERVER_PORTS.to_vec())
    }

    fn configured(port: u16) -> Self {
        Self(vec![port])
    }

    fn iter(&self) -> impl Iterator<Item = u16> + '_ {
        self.0.iter().copied()
    }

    fn description(&self) -> String {
        let ports = self
            .iter()
            .map(|port| port.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        if self.0.len() == 1 {
            format!("port {ports}")
        } else {
            format!("ports {ports}")
        }
    }
}

fn try_server_configs<T>(
    mut config: Arc<AppConfig>,
    ports: &ServerPorts,
    mut request: impl FnMut(&AppConfig) -> Result<T, String>,
) -> Result<(Arc<AppConfig>, T), AppError> {
    let mut failures = Vec::new();
    for port in ports.iter() {
        if port != config.server.port {
            Arc::make_mut(&mut config).server.port = port;
        }
        match request(&config) {
            Ok(response) => return Ok((config, response)),
            Err(error) => failures.push(format!("port {port}: {error}")),
        }
    }

    Err(AppError::ServerUnreachable {
        hostname: config.server.hostname.clone(),
        ports: ports.description(),
        failures: failures.join("; "),
    })
}

fn authenticate(
    client: &BlockingClient<Unauthenticated>,
    config: &ServerConfig,
    cached_token: CachedToken,
) -> Result<BlockingClient<Authenticated>, AppError> {
    authenticate_with_prompt(client, config, cached_token, prompt_login_password)
}

fn authenticate_with_prompt(
    client: &BlockingClient<Unauthenticated>,
    config: &ServerConfig,
    cached_token: CachedToken,
    prompt: impl FnOnce(String) -> io::Result<String>,
) -> Result<BlockingClient<Authenticated>, AppError> {
    let hostname = config.hostname.as_str();
    let identity_scope = config.identity_scope.as_deref();
    let username = config.username.as_str();
    if let Some(token_file) = config.token_file.as_deref() {
        let token = BearerTokenFile::new(token_file)?.read()?;
        return client_call("client.login_with_token", || client.login_with_token(token))
            .map_err(AppError::from);
    }

    let client_id = SessionClientId::new("hubuum-cli")?;
    let cache = session_cache(config, client.base_url())?;
    if matches!(cached_token, CachedToken::Allow) {
        if let Some(cache) = &cache {
            if let Some(client) = resume_session(client, &client_id, cache)? {
                return Ok(client);
            }
        }
        let token =
            if config.session_storage == SessionStorage::File && config.auth_provider.is_none() {
                get_token_from_tokenfile(hostname, identity_scope, username)?
            } else {
                None
            };
        if let Some(token) = token {
            debug!("Found existing token, testing validity...");
            if let Ok(client) = client_call("client.login_with_token", || {
                client.login_with_token(Token::new(token))
            }) {
                return Ok(client);
            }
        }
    }

    if let Some(provider) = &config.auth_provider {
        return authenticate_interaction(
            client,
            config,
            provider.clone(),
            &client_id,
            cache.as_ref(),
            cached_token,
            prompt,
        );
    }

    let password = match config.password.clone() {
        Some(password) => password,
        None => {
            let scope = identity_scope
                .map(|scope| format!(" via {scope}"))
                .unwrap_or_default();
            prompt(format!("Password for {username}{scope} @ {hostname}: "))?
        }
    };

    let credentials = match identity_scope {
        Some(identity_scope) => {
            Credentials::scoped(identity_scope.to_string(), username.to_string(), password)
        }
        None => Credentials::new(username.to_string(), password),
    };
    if let Some(cache) = cache {
        let _login = cache.lock_login()?;
        // Another process may have signed in while we were prompting or waiting
        // for the login lock. Keep the recheck and login/save in one transaction.
        if matches!(cached_token, CachedToken::Allow) {
            if let Some(client) = resume_session(client, &client_id, &cache)? {
                return Ok(client);
            }
        }
        client_call("client.login_session", || {
            client.login_session_with_store(credentials, client_id, cache.store())
        })
    } else {
        client_call("client.login_session", || {
            client.login_session(credentials, client_id)
        })
    }
    .map_err(AppError::from)
}

fn authenticate_interaction(
    client: &BlockingClient<Unauthenticated>,
    config: &ServerConfig,
    provider: AuthenticationProviderId,
    client_id: &SessionClientId,
    cache: Option<&SessionCache>,
    cached_token: CachedToken,
    prompt: impl FnOnce(String) -> io::Result<String>,
) -> Result<BlockingClient<Authenticated>, AppError> {
    let methods = client_call("client.authentication_methods", || {
        client.authentication_methods()
    })?;
    if !methods
        .methods
        .iter()
        .any(|method| method.provider_id == provider)
    {
        return Err(AppError::InvalidOption(
            "The selected provider is not advertised by the server; run auth methods".into(),
        ));
    }
    let driver = InteractionDriver::new()?;
    let mut flow = client_call("client.begin_login_interaction", || {
        client.begin_login_interaction(AuthenticationInteractionRequest::new(
            client_id.clone(),
            provider,
        ))
    })?;
    let cleanup = flow.issued_session_cleanup();
    let interaction_id = flow.id().clone();
    let finish = || -> Result<_, AppError> {
        match flow.next() {
            AuthenticationNext::Browser { .. } => driver.browser(&mut flow, config.no_browser)?,
            AuthenticationNext::Credentials => {
                let password = match config.password.clone() {
                    Some(value) => value,
                    None => prompt(format!(
                        "Password for {} @ {}: ",
                        config.username, config.hostname
                    ))?,
                };
                driver.check_cancelled()?;
                client_call("interaction.submit_credentials", || {
                    flow.submit_credentials(&config.username, password)
                })?;
            }
            _ => return Err(ApiError::InvalidAuthenticationInteraction.into()),
        }
        // Another process may have filled our slot during the prompt or
        // browser visit. Serialize only the recheck and completion.
        driver.check_cancelled()?;
        let _login = cache.map(SessionCache::lock_login).transpose()?;
        driver.check_cancelled()?;
        if let (Some(cache), CachedToken::Allow) = (cache, cached_token) {
            let saved = resume_session(client, client_id, cache)?;
            driver.check_cancelled()?;
            if let Some(saved) = saved {
                cleanup_login(&cleanup, &interaction_id);
                return Ok(saved);
            }
        }
        let authenticated = client_call("interaction.complete", || match cache {
            Some(cache) => flow.complete_with_store(cache.store()),
            None => flow.complete(),
        })?;
        if let Err(error) = driver.check_cancelled() {
            let _ = authenticated.logout();
            return Err(error);
        }
        Ok(authenticated)
    };
    finish().inspect_err(|_| cleanup_login(&cleanup, &interaction_id))
}

fn cleanup_login(cleanup: &IssuedSessionCleanup, id: &AuthenticationInteractionId) {
    if cleanup.revoke().is_err() {
        eprintln!("Authentication cleanup could not be confirmed for interaction {}. Use local recovery administration to inspect/revoke the affected account's sessions before signing in again; do not replay completion.", id.as_str());
    }
}

fn session_cache(
    config: &ServerConfig,
    base_url: &BaseUrl,
) -> Result<Option<SessionCache>, AppError> {
    if config.session_storage == SessionStorage::None {
        return Ok(None);
    }
    let identity = match &config.auth_provider {
        Some(id) => SessionIdentity::for_provider(base_url, id.clone(), &config.username)?,
        None => SessionIdentity::new(base_url, config.identity_scope.as_deref(), &config.username)?,
    };
    Ok(SessionCache::open(
        SessionOptions::new(data_root_dir()?, identity).storage(config.session_storage),
    )?)
}

fn resume_session(
    client: &BlockingClient<Unauthenticated>,
    client_id: &SessionClientId,
    cache: &SessionCache,
) -> Result<Option<BlockingClient<Authenticated>>, AppError> {
    match client_call("client.resume_session", || {
        client.resume_session(client_id.clone(), cache.store())
    }) {
        Ok(client) => Ok(client),
        Err(ApiError::SessionExpired) => Ok(None),
        Err(error) if error.is_status(reqwest::StatusCode::UNAUTHORIZED) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Resume only existing rotating credentials. Inspection/logout must never prompt
/// for a password or turn a missing session into a new login.
pub(crate) fn resume_saved_session(
    config: &AppConfig,
) -> Result<Option<BlockingClient<Authenticated>>, AppError> {
    if config.server.token_file.is_some() || config.server.session_storage == SessionStorage::None {
        return Ok(None);
    }
    for port in ServerPorts::from_config(config).0 {
        let mut candidate = config.clone();
        candidate.server.port = port;
        let client = build_client(&candidate)?;
        if let Some(cache) = session_cache(&candidate.server, client.base_url())? {
            if let Some(client) =
                resume_session(&client, &SessionClientId::new("hubuum-cli")?, &cache)?
            {
                return Ok(Some(client));
            }
        }
    }
    Ok(None)
}

#[derive(Debug, Clone)]
struct BearerTokenFile(PathBuf);

impl BearerTokenFile {
    fn new(path: impl AsRef<Path>) -> Result<Self, AppError> {
        let path = path.as_ref();
        if path.as_os_str().is_empty() {
            return Err(AppError::GeneralConfigError(
                "Bearer token file path cannot be empty".to_string(),
            ));
        }
        Ok(Self(path.to_path_buf()))
    }

    fn read(&self) -> Result<Token, AppError> {
        let contents = read_to_string(&self.0)?;
        let token = contents.trim();
        if token.is_empty() {
            return Err(AppError::GeneralConfigError(format!(
                "Bearer token file '{}' is empty",
                self.0.display()
            )));
        }
        Ok(Token::new(token))
    }
}

impl AppRuntime {
    pub fn new(
        config: Arc<AppConfig>,
        services: Arc<AppServices>,
        catalog: Arc<CatalogStore>,
    ) -> Self {
        Self {
            config,
            services,
            catalog,
        }
    }

    pub fn prompt(&self, session: &SharedReplState) -> String {
        let config = get_config();
        let identity = if let Some(provider) = &config.server.auth_provider {
            // Browser identity comes from Hubuum, not the configured cache label.
            // `whoami` reports the actual principal without an extra prompt RPC.
            format!("session[{}]", provider.as_str())
        } else {
            config
                .server
                .identity_scope
                .as_deref()
                .map(|scope| format!("{}[{scope}]", config.server.username))
                .unwrap_or_else(|| config.server.username.clone())
        };
        let base = format!(
            "{}@{}:{}",
            identity, config.server.hostname, config.server.port
        );
        let scope = session.scope();
        let pagination = session.next_page_command().map(|_| {
            if config.repl.enter_fetches_next_page {
                " [more:Enter Esc:cancel]"
            } else {
                " [more Esc:cancel]"
            }
        });
        let status = self
            .services
            .background()
            .prompt_status()
            .map(|s| format!("{s} "))
            .unwrap_or_default();
        let background = self
            .services
            .background()
            .take_prompt_badge()
            .map(|badge| format!("{badge} "))
            .unwrap_or_default();
        let pagination = pagination.unwrap_or_default();
        let base = paint(ThemeRole::Prompt, base);
        if scope.is_empty() {
            format!("{status}{background}{base}{pagination} > ")
        } else {
            format!(
                "{status}{background}{base} [{}]{pagination} > ",
                scope.join(" ")
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs::write;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::thread;

    use hubuum_client::{blocking::Client, MockTransport, TransportResponse};
    use reqwest::{header::AUTHORIZATION, Method, StatusCode};
    use tempfile::tempdir;

    use super::{
        authenticate, build_client, probe_server, try_server_configs, BearerTokenFile, CachedToken,
        ServerPorts,
    };
    use crate::config::AppConfig;
    use crate::defaults::Defaults;
    use crate::models::Protocol;

    #[test]
    fn browser_origin_is_validated_when_building_the_client() {
        let mut config = AppConfig::default();
        config.server.browser_origin = Some("https://login.example.com".into());
        assert!(build_client(&config).is_ok());
        config.server.browser_origin = Some("http://login.example.com".into());
        assert!(build_client(&config).is_err());
        config.server.browser_origin = Some("https://login.example.com/path".into());
        assert!(build_client(&config).is_err());
    }

    #[test]
    fn default_server_ports_prefer_https_then_legacy_port() {
        assert_eq!(ServerPorts::defaults().0, vec![443, 8080]);
        assert_eq!(Defaults::SERVER_PORT, 443);
    }

    #[test]
    fn server_port_selection_tries_candidates_in_order() {
        let ports = ServerPorts::defaults();
        let mut attempts = Vec::new();
        let config = Arc::new(AppConfig::default());

        let (selected, ()) = try_server_configs(config, &ports, |candidate| {
            let port = candidate.server.port;
            attempts.push(port);
            if port == 8080 {
                Ok(())
            } else {
                Err("connection refused".to_string())
            }
        })
        .expect("the fallback port should be selected");

        assert_eq!(attempts, vec![443, 8080]);
        assert_eq!(selected.server.port, 8080);
    }

    #[test]
    fn configured_server_port_is_the_only_candidate() {
        let ports = ServerPorts::configured(8443);
        let mut attempts = Vec::new();
        let config = Arc::new(AppConfig::default());

        let error = try_server_configs(config, &ports, |candidate| {
            let port = candidate.server.port;
            attempts.push(port);
            Err::<(), _>("connection refused".to_string())
        })
        .expect_err("an unreachable configured port should fail");

        assert_eq!(attempts, vec![8443]);
        assert!(error.to_string().contains("port 8443"));
    }

    #[test]
    fn health_probe_rejects_redirect_responses() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("health listener should bind");
        let port = listener
            .local_addr()
            .expect("health listener should have an address")
            .port();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("health request should arrive");
            let mut request = Vec::new();
            let mut buffer = [0_u8; 1024];
            loop {
                let count = stream
                    .read(&mut buffer)
                    .expect("request should be readable");
                if count == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..count]);
                if request.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
            }
            assert!(String::from_utf8(request)
                .expect("request should be UTF-8")
                .starts_with("GET /healthz HTTP/1.1\r\n"));
            write!(
                stream,
                "HTTP/1.1 302 Found\r\nLocation: /login\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .expect("redirect response should be written");
        });

        let mut config = AppConfig::default();
        config.server.hostname = "127.0.0.1".to_string();
        config.server.port = port;
        config.server.protocol = Protocol::Http;

        let error = probe_server(&config).expect_err("redirect should not pass the health probe");

        assert!(error.contains("HTTP 302 Found"));
        server.join().expect("health server should finish");
    }

    #[test]
    fn token_file_validation_switches_api_version_only_on_not_found() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("token");
        write(&path, "fixture-token").unwrap();
        let mut config = AppConfig::default().server;
        config.token_file = Some(path.to_str().unwrap().into());

        for status in [
            StatusCode::OK,
            StatusCode::NOT_FOUND,
            StatusCode::UNAUTHORIZED,
        ] {
            let transport = MockTransport::default();
            transport.push_response(TransportResponse::empty(status));
            if status == StatusCode::NOT_FOUND {
                transport.push_response(TransportResponse::empty(StatusCode::OK));
            }
            let client = Client::builder_from_url("https://example.invalid")
                .unwrap()
                .with_transport(Arc::new(transport.clone()))
                .build()
                .unwrap();
            let result = authenticate(&client, &config, CachedToken::Allow);
            assert_eq!(result.is_ok(), status != StatusCode::UNAUTHORIZED);
            let requests = transport.requests();
            for request in &requests {
                assert_eq!(request.method, Method::GET);
                assert_eq!(request.headers[AUTHORIZATION], "Bearer fixture-token");
            }
            let paths: Vec<_> = requests.iter().map(|request| request.url.path()).collect();
            // The SDK owns route preference. A missing route must try the other
            // version once; an invalid token must never trigger a second attempt.
            const V0: &str = "/api/v0/auth/validate";
            const V1: &str = "/api/v1/auth/validate";
            if status == StatusCode::NOT_FOUND {
                assert!(matches!(paths.as_slice(), [V0, V1] | [V1, V0]), "{paths:?}");
            } else {
                assert!(matches!(paths.as_slice(), [V0 | V1]), "{paths:?}");
            }
        }
    }

    #[test]
    fn bearer_token_file_trims_surrounding_whitespace() {
        let directory = tempdir().expect("temporary directory should be created");
        let path = directory.path().join("token");
        write(&path, "  service-account-token\n").expect("token file should be written");

        let token = BearerTokenFile::new(&path)
            .expect("path should be accepted")
            .read()
            .expect("token should be read");

        assert_eq!(token.as_str(), "service-account-token");
    }

    #[test]
    fn bearer_token_file_rejects_empty_tokens() {
        let directory = tempdir().expect("temporary directory should be created");
        let path = directory.path().join("token");
        write(&path, " \n").expect("token file should be written");

        let error = BearerTokenFile::new(&path)
            .expect("path should be accepted")
            .read()
            .expect_err("empty token should be rejected");

        assert!(error.to_string().contains("is empty"));
    }
}

#[cfg(all(test, target_os = "linux"))]
mod authentication_cache_tests {
    use std::env::{remove_var, set_var, var_os};
    use std::ffi::OsString;
    use std::fs::{create_dir_all, read, read_dir, write};
    use std::sync::{mpsc, Arc};
    use std::thread;
    use std::time::Duration;

    use hubuum_client::{blocking::Client, MockTransport, TransportResponse};
    use reqwest::{header::AUTHORIZATION, Method, StatusCode};
    use serde_json::{from_slice, json, Value};
    use serial_test::serial;
    use tempfile::tempdir;

    use super::{authenticate, authenticate_with_prompt, CachedToken};
    use crate::config::AppConfig;
    use crate::files::{get_token_file, get_token_from_tokenfile};
    use crate::models::SessionStorage;

    // dirs uses XDG_DATA_HOME on Linux. Restore it even if an assertion fails.
    struct DataDirectory(Option<OsString>);

    impl Drop for DataDirectory {
        fn drop(&mut self) {
            match &self.0 {
                Some(value) => set_var("XDG_DATA_HOME", value),
                None => remove_var("XDG_DATA_HOME"),
            }
        }
    }

    #[test]
    #[serial]
    fn authentication_reuses_legacy_tokens_and_persists_new_sessions() {
        let _restore = DataDirectory(var_os("XDG_DATA_HOME"));
        for (cached, valid, policy) in [
            (true, true, CachedToken::Allow),
            (true, false, CachedToken::Allow),
            (false, false, CachedToken::Allow),
            (true, true, CachedToken::Skip),
        ] {
            let directory = tempdir().unwrap();
            set_var("XDG_DATA_HOME", directory.path());
            if cached {
                std::fs::write(
                    get_token_file().unwrap(),
                    json!([{"hostname":"example.invalid", "identity_scope":"corp", "username":"alice", "token":"cached-token"}]).to_string(),
                ).unwrap();
            }
            let transport = MockTransport::default();
            let validate = cached && matches!(policy, CachedToken::Allow);
            if validate {
                transport.push_response(TransportResponse::empty(if valid {
                    StatusCode::OK
                } else {
                    StatusCode::UNAUTHORIZED
                }));
            }
            let reuse = validate && valid;
            if !reuse {
                transport.push_response(
                    TransportResponse::json(
                        StatusCode::OK,
                        &json!({
                            "session_id":"550e8400-e29b-41d4-a716-446655440000",
                            "token_type":"Bearer",
                            "access_token":"fresh-token",
                            "refresh_token":"refresh-secret",
                            "access_expires_at":chrono::Utc::now()+chrono::Duration::minutes(15),
                            "refresh_expires_at":chrono::Utc::now()+chrono::Duration::days(7),
                            "absolute_expires_at":chrono::Utc::now()+chrono::Duration::days(30)
                        }),
                    )
                    .unwrap(),
                );
            }
            let client = Client::builder_from_url("https://example.invalid")
                .unwrap()
                .with_transport(Arc::new(transport.clone()))
                .build()
                .unwrap();
            let password = format!("fixture-{}", rand::random::<u64>());
            let mut config = AppConfig::default().server;
            config.hostname = "example.invalid".into();
            config.identity_scope = Some("corp".into());
            config.username = "alice".into();
            config.password = Some(password.clone());
            let client = authenticate(&client, &config, policy).unwrap();
            let expected = if reuse { "cached-token" } else { "fresh-token" };
            assert_eq!(client.token().unwrap().as_str(), expected);
            assert_eq!(
                get_token_from_tokenfile("example.invalid", Some("corp"), "alice")
                    .unwrap()
                    .as_deref(),
                cached.then_some("cached-token")
            );
            assert!(get_token_from_tokenfile("example.invalid", None, "alice")
                .unwrap()
                .is_none());
            let requests = transport.requests();
            assert_eq!(requests.len(), usize::from(validate) + usize::from(!reuse));
            if validate {
                assert_eq!(requests[0].method, Method::GET);
                assert!(matches!(
                    requests[0].url.path(),
                    "/api/v0/auth/validate" | "/api/v1/auth/validate"
                ));
                assert_eq!(requests[0].headers[AUTHORIZATION], "Bearer cached-token");
            }
            if !reuse {
                let request = requests.last().unwrap();
                assert_eq!(request.method, Method::POST);
                assert_eq!(request.url.path(), "/api/v1/auth/login");
                assert_eq!(
                    from_slice::<Value>(request.body()).unwrap(),
                    json!({"identity_scope":"corp", "name":"alice", "password":password, "client_id":"hubuum-cli"})
                );
            }
        }
    }

    #[test]
    #[serial]
    fn concurrent_cache_misses_reuse_the_first_login_after_prompting() {
        let _restore = DataDirectory(var_os("XDG_DATA_HOME"));
        for expired_cache in [false, true] {
            let directory = tempdir().unwrap();
            set_var("XDG_DATA_HOME", directory.path());
            let now = chrono::Utc::now();
            let pair = json!({
                "session_id":"shared-cold-start", "token_type":"Bearer",
                "access_token":"shared-access", "refresh_token":"shared-refresh",
                "access_expires_at":now + chrono::Duration::minutes(15),
                "refresh_expires_at":now + chrono::Duration::days(7),
                "absolute_expires_at":now + chrono::Duration::days(30)
            });
            if expired_cache {
                let root = directory.path().join("hubuum_cli");
                create_dir_all(&root).unwrap();
                let mut expired = pair.clone();
                expired["session_id"] = json!("expired-session");
                for key in [
                    "access_expires_at",
                    "refresh_expires_at",
                    "absolute_expires_at",
                ] {
                    expired[key] = json!(now - chrono::Duration::minutes(1));
                }
                write(root.join("sessions.json"), json!([{
                    "identity": {"base_url":"https://example.invalid/", "identity_scope":null, "username":"alice"},
                    "session": {"base_url":"https://example.invalid/", "client_id":"hubuum-cli",
                        "refresh_at":expired["access_expires_at"], "pair":expired}
                }]).to_string()).unwrap();
            }
            let transport = MockTransport::default();
            transport.push_response(TransportResponse::json(StatusCode::OK, &pair).unwrap());
            // Validation only requires a successful response. If the second
            // caller logs in instead, let it succeed with a different family
            // so the first client's next request reproduces SessionExpired.
            let mut other_pair = pair;
            other_pair["session_id"] = json!("uncoordinated-second-login");
            other_pair["access_token"] = json!("other-access");
            other_pair["refresh_token"] = json!("other-refresh");
            transport.push_response(TransportResponse::json(StatusCode::OK, &other_pair).unwrap());
            for _ in 0..2 {
                transport
                    .push_response(TransportResponse::json(StatusCode::OK, &json!([])).unwrap());
            }
            let mut config = AppConfig::default().server;
            config.hostname = "example.invalid".into();
            config.username = "alice".into();
            let clients = thread::scope(|scope| {
                let (ready, prompts) = mpsc::channel();
                let mut starts = Vec::new();
                let mut handles = Vec::new();
                for _ in 0..2 {
                    let (start, wait) = mpsc::channel();
                    starts.push(start);
                    let ready = ready.clone();
                    let config = &config;
                    let transport = transport.clone();
                    handles.push(scope.spawn(move || {
                        let client = Client::builder_from_url("https://example.invalid")
                            .unwrap()
                            .with_transport(Arc::new(transport))
                            .build()
                            .unwrap();
                        authenticate_with_prompt(&client, config, CachedToken::Allow, |_| {
                            ready.send(()).unwrap();
                            wait.recv_timeout(Duration::from_secs(10)).unwrap();
                            Ok("fixture-password".into())
                        })
                    }));
                }
                // Both independent stores must miss before either password is
                // supplied, forcing both callers through the cold-start path.
                for _ in 0..2 {
                    prompts.recv_timeout(Duration::from_secs(10)).unwrap();
                }
                for start in starts {
                    start.send(()).unwrap();
                }
                handles
                    .into_iter()
                    .map(|handle| handle.join().unwrap().unwrap())
                    .collect::<Vec<_>>()
            });
            // Exercise both clients after both logins finish: replacing either
            // session family would now fail the SDK's reload before the request.
            for client in clients {
                assert_eq!(client.token().unwrap().as_str(), "shared-access");
                assert!(client.classes().query().list().unwrap().is_empty());
            }
            let paths = transport
                .requests()
                .into_iter()
                .map(|request| request.url.path().to_owned())
                .collect::<Vec<_>>();
            assert_eq!(paths.len(), 4);
            assert_eq!(paths[0], "/api/v1/auth/login");
            assert_eq!(paths[1], "/api/v1/auth/validate");
            assert_eq!(
                paths
                    .iter()
                    .filter(|path| *path == "/api/v1/auth/login")
                    .count(),
                1
            );
        }
    }

    #[test]
    #[serial]
    fn memory_only_logins_ignore_existing_caches_and_never_create_session_files() {
        let _restore = DataDirectory(var_os("XDG_DATA_HOME"));
        for existing_cache in [false, true] {
            let directory = tempdir().unwrap();
            set_var("XDG_DATA_HOME", directory.path());
            let root = directory.path().join("hubuum_cli");
            if existing_cache {
                create_dir_all(&root).unwrap();
                // Reading either cache would fail. Disabling storage must ignore
                // both without deleting them or acquiring a session lock.
                for name in ["token.json", "sessions.json"] {
                    write(root.join(name), b"untouched-invalid-cache").unwrap();
                }
            }
            let transport = MockTransport::default();
            let mut config = AppConfig::default().server;
            config.hostname = "example.invalid".into();
            config.username = "alice".into();
            config.password = Some(format!("fixture-{}", rand::random::<u64>()));
            config.session_storage = SessionStorage::None;
            for index in 0..2 {
                let access = format!("memory-access-{index}");
                transport.push_response(TransportResponse::json(StatusCode::OK, &json!({
                    "session_id":format!("memory-session-{index}"), "token_type":"Bearer",
                    "access_token":access, "refresh_token":format!("memory-refresh-{index}"),
                    "access_expires_at":chrono::Utc::now()+chrono::Duration::minutes(15),
                    "refresh_expires_at":chrono::Utc::now()+chrono::Duration::days(7),
                    "absolute_expires_at":chrono::Utc::now()+chrono::Duration::days(30)
                })).unwrap());
                let client = Client::builder_from_url("https://example.invalid")
                    .unwrap()
                    .with_transport(Arc::new(transport.clone()))
                    .build()
                    .unwrap();
                let authenticated = authenticate(&client, &config, CachedToken::Allow).unwrap();
                assert_eq!(authenticated.token().unwrap().as_str(), access);
            }
            let requests = transport.requests();
            assert_eq!(requests.len(), 2);
            assert!(requests
                .iter()
                .all(|request| request.url.path() == "/api/v1/auth/login"));
            if existing_cache {
                assert_eq!(read_dir(&root).unwrap().count(), 2);
                for name in ["token.json", "sessions.json"] {
                    assert_eq!(read(root.join(name)).unwrap(), b"untouched-invalid-cache");
                }
            } else {
                assert!(!root.exists());
            }
        }
    }

    #[test]
    #[serial]
    fn memory_only_setting_preserves_explicit_token_file_authentication() {
        let _restore = DataDirectory(var_os("XDG_DATA_HOME"));
        let directory = tempdir().unwrap();
        set_var("XDG_DATA_HOME", directory.path());
        let path = directory.path().join("explicit-token");
        write(&path, "explicit-service-token").unwrap();
        let transport = MockTransport::default();
        transport.push_response(TransportResponse::empty(StatusCode::OK));
        let client = Client::builder_from_url("https://example.invalid")
            .unwrap()
            .with_transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        let mut config = AppConfig::default().server;
        config.session_storage = SessionStorage::None;
        config.token_file = Some(path.to_str().unwrap().into());
        let authenticated = authenticate(&client, &config, CachedToken::Allow).unwrap();
        assert_eq!(
            authenticated.token().unwrap().as_str(),
            "explicit-service-token"
        );
        let requests = transport.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method, Method::GET);
        assert_eq!(
            requests[0].headers[AUTHORIZATION],
            "Bearer explicit-service-token"
        );
        assert!(!directory.path().join("hubuum_cli").exists());
    }
}

#[cfg(test)]
mod interaction_login_tests {
    use super::{authenticate_interaction, authenticate_with_prompt, CachedToken};
    use crate::config::AppConfig;
    use crate::models::SessionStorage;
    use chrono::{Duration, Utc};
    use hubuum_client::{blocking::Client, MockTransport, TransportResponse};
    use hubuum_client::{AuthenticationProviderId, SessionClientId, Unauthenticated};
    use hubuum_session::{SessionCache, SessionIdentity, SessionOptions};
    use reqwest::StatusCode;
    use serde_json::from_value;
    use serde_json::json;
    use serial_test::serial;
    use std::fs::File;
    use std::sync::Arc;
    use tempfile::tempdir;

    fn credential_interaction() -> (MockTransport, Client<Unauthenticated>) {
        let transport = MockTransport::default();
        let now = Utc::now();
        for body in [
            json!({"interaction_version":1,"methods":[{"provider_id":"local","name":"local","kind":"local","interaction":"credentials","fresh_authentication":true}]}),
            json!({"interaction_version":1,"id":"aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaaaaa","redemption_secret":format!("hai1.{}","a".repeat(64)),"expires_at":now+Duration::minutes(5),"interval_seconds":1,"next":{"kind":"credentials"}}),
            json!({"id":"aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaaaaa","state":"ready","expires_at":now+Duration::minutes(5)}),
        ] {
            transport.push_response(TransportResponse::json(StatusCode::OK, &body).unwrap());
        }
        let client = Client::builder_from_url("https://example.invalid")
            .unwrap()
            .with_transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        (transport, client)
    }

    #[test]
    #[serial]
    fn typed_credential_interaction_installs_an_ordinary_session() {
        let (transport, client) = credential_interaction();
        let now = Utc::now();
        transport.push_response(TransportResponse::json(StatusCode::OK, &json!({
            "session_id":"bbbbbbbb-bbbb-4bbb-bbbb-bbbbbbbbbbbb","token_type":"Bearer",
            "access_token":"fixture-access","refresh_token":"fixture-refresh",
            "access_expires_at":now+Duration::minutes(10),"refresh_expires_at":now+Duration::days(1),
            "absolute_expires_at":now+Duration::days(7)
        })).unwrap());
        let mut config = AppConfig::default().server;
        config.auth_provider = Some(AuthenticationProviderId::local());
        config.password = Some("fixture-password".into());
        config.session_storage = SessionStorage::None;
        let client = authenticate_with_prompt(&client, &config, CachedToken::Skip, |_| {
            panic!("must not prompt")
        })
        .unwrap();
        assert_eq!(client.token().unwrap().as_str(), "fixture-access");
        assert!(client.session_info().is_some());
        let requests = transport.requests();
        assert_eq!(requests.len(), 4);
        assert!(requests[2].headers["authorization"]
            .to_str()
            .unwrap()
            .starts_with("Hubuum-Interaction hai1."));
        assert!(!requests[3].headers["authorization"]
            .to_str()
            .unwrap()
            .starts_with("Bearer "));
    }

    #[test]
    #[serial]
    fn provider_login_reuses_a_session_saved_during_the_prompt() {
        let (transport, client) = credential_interaction();
        transport.push_response(TransportResponse::json(StatusCode::OK, &json!({})).unwrap());
        for _ in 0..2 {
            transport.push_response(TransportResponse::empty(StatusCode::NO_CONTENT));
        }

        let directory = tempdir().unwrap();
        let provider = AuthenticationProviderId::local();
        let identity =
            SessionIdentity::for_provider(client.base_url(), provider.clone(), "alice").unwrap();
        let cache = SessionCache::open(
            SessionOptions::new(directory.path(), identity).storage(SessionStorage::File),
        )
        .unwrap()
        .unwrap();
        drop(cache.lock_login().unwrap());
        let mut config = AppConfig::default().server;
        config.username = "alice".into();
        let authenticated = authenticate_interaction(
            &client,
            &config,
            provider,
            &SessionClientId::new("hubuum-cli").unwrap(),
            Some(&cache),
            CachedToken::Allow,
            |_| {
                let lock = File::options()
                    .read(true)
                    .write(true)
                    .open(directory.path().join("providers/sessions.login.lock"))
                    .unwrap();
                lock.try_lock()
                    .expect("prompt must not hold the login lock");
                let now = Utc::now();
                let session = from_value(json!({
                    "base_url": "https://example.invalid/", "client_id": "hubuum-cli",
                    "refresh_at": now + Duration::minutes(5),
                    "pair": {
                        "session_id": "winner", "token_type": "Bearer",
                        "access_token": "shared-access", "refresh_token": "shared-refresh",
                        "access_expires_at": now + Duration::minutes(10),
                        "refresh_expires_at": now + Duration::days(1),
                        "absolute_expires_at": now + Duration::days(7)
                    }
                }))
                .unwrap();
                cache.store().lock().unwrap().save(Some(&session)).unwrap();
                Ok("fixture-password".into())
            },
        )
        .unwrap();
        assert_eq!(authenticated.token().unwrap().as_str(), "shared-access");
        let requests = transport.requests();
        assert_eq!(requests.len(), 6);
        assert!(requests[3].url.path().ends_with("/auth/validate"));
        assert!(requests[4].url.path().ends_with("/cancel"));
        assert!(requests[5].url.path().ends_with("/issued-session/revoke"));
    }
}
