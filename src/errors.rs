use std::io::Error as StdIoError;
use std::num::ParseIntError;
use std::str::ParseBoolError;

use config::ConfigError;
use hubuum_client::{ApiError, TaskId};
use hubuum_filter::PipelineError as FilterPipelineError;
use hubuum_query::QueryError;
use hubuum_session::SessionError;
use hubuum_theme::ThemeError;
use jqesque::JqesqueError;
use regex::Error as RegexError;
use serde_json::Error as JsonError;
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReauthenticationRetry {
    Safe,
    Unsafe,
}

impl From<ThemeError> for AppError {
    fn from(error: ThemeError) -> Self {
        Self::ConfigError(error.to_string())
    }
}

#[derive(Error, Debug)]
pub enum AppError {
    #[error("Command not found: {0}")]
    CommandNotFound(String),

    #[error("Failed to execute command: {0}")]
    CommandExecutionError(String),

    #[error("Error parsing arguments: {0}")]
    ParseError(String),

    #[error("Invalid input")]
    InvalidInput,

    #[error("Invalid option: {0}")]
    InvalidOption(String),

    #[error("Boolean flag options with value: {0:?}")]
    PopulatedFlagOptions(Vec<String>),

    #[error("Integer parse error: {0}")]
    ParseIntError(#[from] ParseIntError),

    #[error("JSON parse error: {0}")]
    ParseJsonError(#[from] JsonError),

    #[error("Boolean parse error: {0}")]
    ParseBoolError(#[from] ParseBoolError),

    #[error("Missing required options: {0:?}")]
    MissingOptions(Vec<String>),

    #[error("Duplicate options: {0:?}")]
    DuplicateOptions(Vec<String>),

    #[error("IO error: {0:?}")]
    IoError(#[from] StdIoError),

    #[error("HTTP Error: {0}")]
    HttpError(String),

    #[error("Unable to reach Hubuum server {hostname} on {ports}: {failures}")]
    ServerUnreachable {
        hostname: String,
        ports: String,
        failures: String,
    },

    #[error("Regular expression error: {0}")]
    RegexError(#[from] RegexError),

    #[error(transparent)]
    PipelineError(#[from] FilterPipelineError),

    #[error("File locking error")]
    LockError,

    #[error("Output format error")]
    FormatError,

    #[allow(dead_code)]
    #[error("Error reading configuration file: {0}")]
    ConfigError(String),

    #[error("Failed to initialize configuration: {0}")]
    ConfigurationError(#[from] ConfigError),

    #[error("REPL error: {0}")]
    ReplError(String),

    #[error("Unable to determine data directory: {0}")]
    DataDirError(String),

    #[error("API error: {0}")]
    ApiError(#[from] ApiError),

    #[error("{source}. Inspect with 'task show {task}' or resume with 'task wait {task}'.")]
    TaskWait {
        task: TaskId,
        #[source]
        source: ApiError,
    },

    // A failed approval proof says nothing about the login session. Keep the
    // cause for diagnostics without routing it through REPL reauthentication.
    #[error("Credential approval failed: {0}")]
    CredentialApproval(#[source] Box<AppError>),

    #[error(transparent)]
    SessionStorage(#[from] SessionError),

    #[error("{source}")]
    UnauthorizedCommand {
        retry: ReauthenticationRetry,
        #[source]
        source: Box<AppError>,
    },

    #[error("Session reauthentication failed after {request}: {source}")]
    ReauthenticationFailed {
        request: String,
        #[source]
        source: Box<AppError>,
    },

    #[error(
        "Session renewed after {request}, but the command was not retried because it may have changed server state before authentication failed. Review the current state, then run it again if appropriate."
    )]
    CommandNotRetried { request: String },

    #[allow(dead_code)]
    #[error("Multiple entities found: {0}")]
    MultipleEntitiesFound(String),

    #[allow(dead_code)]
    #[error("Entity not found: {0}")]
    EntityNotFound(String),

    #[allow(dead_code)]
    #[error("Quiet error")]
    Quiet,

    #[error("Jqesque error: {0}")]
    JqesqueError(#[from] JqesqueError),

    #[error("Error parsing JSONPath: {0}")]
    JsonPathError(String),

    #[error("Configuration error: {0}")]
    GeneralConfigError(String),

    #[error("Extension protocol error for {pack} ({command}): {message}")]
    ExtensionProtocol {
        pack: String,
        command: String,
        message: String,
    },

    #[error("Extension {pack} command {command} failed [{code}]: {message}{details}")]
    ExtensionCommand {
        pack: String,
        command: String,
        code: String,
        message: String,
        details: String,
    },

    #[error("Extension workflow error for {pack} ({command}): {message}")]
    ExtensionWorkflow {
        pack: String,
        command: String,
        message: String,
    },

    #[error(
        "Extension workflow {pack} ({workflow}) step {step} invoking {command} failed: {source}"
    )]
    ExtensionWorkflowStep {
        pack: String,
        workflow: String,
        step: String,
        command: String,
        #[source]
        source: Box<AppError>,
    },

    #[error("{source}")]
    WithWarnings {
        warnings: Vec<String>,
        #[source]
        source: Box<AppError>,
    },
}

impl AppError {
    pub fn with_warnings(self, warnings: Vec<String>) -> Self {
        if warnings.is_empty() {
            self
        } else {
            Self::WithWarnings {
                warnings,
                source: Box::new(self),
            }
        }
    }

    pub fn for_command(self, retry: ReauthenticationRetry) -> Self {
        if self.is_unauthorized() {
            Self::UnauthorizedCommand {
                retry,
                source: Box::new(self),
            }
        } else {
            self
        }
    }

    pub fn is_unauthorized(&self) -> bool {
        self.api_error().is_some_and(|error| {
            matches!(error, ApiError::SessionExpired)
                || error.status() == Some(reqwest::StatusCode::UNAUTHORIZED)
        })
    }

    pub fn reauthentication_retry(&self) -> Option<ReauthenticationRetry> {
        match self {
            Self::UnauthorizedCommand { retry, .. } => Some(*retry),
            _ => None,
        }
    }

    pub fn unauthorized_request(&self) -> String {
        let Some(error) = self.api_error() else {
            return "an authenticated request".to_string();
        };
        let method = error
            .request_method()
            .map(ToString::to_string)
            .unwrap_or_else(|| "request".to_string());
        let target = error
            .request_url()
            .map(redacted_request_target)
            .unwrap_or_else(|| "the Hubuum API".to_string());
        format!("{method} {target}")
    }

    pub fn api_error(&self) -> Option<&ApiError> {
        match self {
            Self::ApiError(error) | Self::TaskWait { source: error, .. } => Some(error),
            Self::UnauthorizedCommand { source, .. }
            | Self::WithWarnings { source, .. }
            | Self::ExtensionWorkflowStep { source, .. } => source.api_error(),
            _ => None,
        }
    }
}

fn redacted_request_target(url: &str) -> String {
    reqwest::Url::parse(url).map_or_else(
        |_| url.split('?').next().unwrap_or(url).to_string(),
        |url| url.path().to_string(),
    )
}

impl From<QueryError> for AppError {
    fn from(error: QueryError) -> Self {
        match error {
            QueryError::ParseError(message) => Self::ParseError(message),
            QueryError::InvalidOption(message) => Self::InvalidOption(message),
        }
    }
}

#[cfg(test)]
mod session_tests {
    use super::{AppError, ReauthenticationRetry};
    use hubuum_client::ApiError;

    #[test]
    fn expired_sessions_preserve_command_replay_safety() {
        for retry in [ReauthenticationRetry::Safe, ReauthenticationRetry::Unsafe] {
            let error = AppError::from(ApiError::SessionExpired).for_command(retry);
            assert!(error.is_unauthorized());
            assert_eq!(error.reauthentication_retry(), Some(retry));
        }
    }
}
