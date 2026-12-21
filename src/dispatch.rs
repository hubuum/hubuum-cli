use std::sync::Arc;

use crate::diagnostics;
use hubuum_filter::{split_pipeline, statement_help, PipeStage};
use shlex::split;

use crate::app::AppRuntime;
use crate::catalog::{
    CatalogStore, CommandCatalog, CommandContext, CommandInvocation, CommandOutcome,
    ResolvedCommand, ScopeAction,
};
use crate::commands::{render_format, table_headers};
use crate::config::get_config;
use crate::domain::expand_command_aliases;
use crate::errors::AppError;
use crate::output::{
    add_error, add_warning, append_line, reset_output, set_pipeline, set_pipeline_suffix,
    set_render_format, set_table_headers, take_output, OutputSnapshot, RenderFormat,
};
use crate::redirection::{split_redirect_candidate, OutputRedirect};
use crate::repl::SharedReplState;
use crate::tokenizer::CommandTokenizer;

pub async fn execute_line(
    app: Arc<AppRuntime>,
    session: &SharedReplState,
    line: &str,
) -> Result<CommandOutcome, AppError> {
    diagnostics::command(diagnostics::stage(
        "execute",
        execute_scoped_line(app, session, line),
    ))
    .await
}

async fn execute_scoped_line(
    app: Arc<AppRuntime>,
    session: &SharedReplState,
    line: &str,
) -> Result<CommandOutcome, AppError> {
    let catalog = app.catalog.snapshot();
    let scope = session.scope();
    let aliases = get_config();
    let expansion = expand_command_aliases(&catalog, &scope, &aliases.aliases, line)?;
    let (line, redirect) = prepare_redirect(&catalog, &scope, expansion.line())?;
    let mut outcome = execute_line_inner(app, session, &line, redirect.is_none()).await?;
    outcome.redirect = redirect;
    Ok(outcome)
}

async fn execute_line_inner(
    app: Arc<AppRuntime>,
    session: &SharedReplState,
    line: &str,
    stream_output: bool,
) -> Result<CommandOutcome, AppError> {
    let catalog = app.catalog.snapshot();
    reset_output()?;
    if let Some(help) = statement_help(line)? {
        return render_pipeline_inspection(help);
    }
    let (mut line, mut pipeline, mut pipeline_suffix) = process_filter(line)?;
    let mut parts =
        split(&line).ok_or_else(|| AppError::ParseError("Parsing input failed".to_string()))?;

    if parts.len() == 1 && parts[0] == "next" {
        let Some(next_page_command) = session.next_page_command() else {
            return Ok(CommandOutcome::default());
        };
        let (next_line, next_pipeline, next_pipeline_suffix) = process_filter(&next_page_command)?;
        line = next_line;
        pipeline = next_pipeline;
        pipeline_suffix = next_pipeline_suffix;
        parts =
            split(&line).ok_or_else(|| AppError::ParseError("Parsing input failed".to_string()))?;
    }

    if parts.is_empty() {
        return Ok(CommandOutcome::default());
    }

    if is_help_alias(&parts) {
        return render_help(&app, &session.scope(), &parts[1..]);
    }

    if let Some(path) = scope_help_path(&catalog, &session.scope(), &parts) {
        return render_help(&app, &session.scope(), path);
    }

    if parts[0] == "exit" || parts[0] == "quit" {
        return Ok(CommandOutcome {
            output: Default::default(),
            scope_action: if session.scope().is_empty() {
                ScopeAction::ExitRepl
            } else {
                ScopeAction::ExitScope
            },
            ..Default::default()
        });
    }

    let current_scope = session.scope();
    if parts.len() == 1 && parts[0] == ".." {
        return Ok(CommandOutcome {
            output: Default::default(),
            scope_action: parent_scope_action(&current_scope),
            ..Default::default()
        });
    }

    if catalog.resolve_scope(&current_scope, &parts).is_some() {
        let mut next_scope = current_scope;
        next_scope.extend(parts);
        return Ok(CommandOutcome {
            output: Default::default(),
            scope_action: ScopeAction::Enter(next_scope),
            ..Default::default()
        });
    }

    let resolved = catalog.resolve_command(&current_scope, &parts)?;
    let option_defs = resolved
        .command
        .options
        .iter()
        .map(|option| option.to_cli_option())
        .collect::<Vec<_>>();
    let tokens = CommandTokenizer::new_without_value_source_resolution_at(
        &line,
        resolved.command_index,
        &option_defs,
    )?;
    let options = tokens.get_options();
    if options.contains_key("debug") {
        diagnostics::enable();
    }
    set_render_format(render_format(&tokens)?)?;
    set_table_headers(table_headers(&tokens)?)?;
    if options.contains_key("help") || options.contains_key("h") {
        return render_help(
            &app,
            &resolved.scope_path,
            &resolved.command_path[resolved.scope_path.len()..],
        );
    }
    let invocation = CommandInvocation {
        stream_output,
        raw_line: line.clone(),
        command_index: resolved.command_index,
        command_path: resolved.command_path.clone(),
        pipeline,
        pipeline_suffix,
    };
    let ctx = CommandContext {
        config: get_config(),
        services: Some(app.services.clone()),
        catalog: app.catalog.clone(),
    };

    resolved
        .command
        .handler
        .execute(ctx, invocation)
        .await
        .map_err(|error| error.for_command(resolved.command.reauthentication_retry))
}

fn scope_help_path<'a>(
    catalog: &CommandCatalog,
    scope: &[String],
    parts: &'a [String],
) -> Option<&'a [String]> {
    let (last, path) = parts.split_last()?;
    (matches!(last.as_str(), "help" | "?" | "--help" | "-h")
        && !path.is_empty()
        && catalog.resolve_scope(scope, path).is_some())
    .then_some(path)
}

fn is_help_alias(parts: &[String]) -> bool {
    matches!(parts.first().map(String::as_str), Some("help" | "?"))
        && !parts.iter().skip(1).any(|part| part.starts_with('-'))
}

fn parent_scope_action(current_scope: &[String]) -> ScopeAction {
    if current_scope.is_empty() {
        ScopeAction::None
    } else {
        ScopeAction::ExitScope
    }
}

pub fn can_execute_offline(catalog: &CommandCatalog, line: &str) -> bool {
    let aliases = get_config();
    let Ok(expansion) = expand_command_aliases(catalog, &[], &aliases.aliases, line) else {
        return false;
    };
    let line = expansion.line();
    if !matches!(statement_help(line), Ok(None)) {
        return true;
    }
    let line = match split_redirect_candidate(line) {
        Ok(Some(candidate)) => candidate.line,
        Ok(None) => line.to_string(),
        Err(_) => return false,
    };
    let Ok(parts) = invocation_parts(&line) else {
        return false;
    };
    let extension_offline = parts.first().is_some_and(|part| part == "extension")
        && catalog
            .resolve_command(&[], &parts)
            .map_or(true, |resolved| {
                !resolved.command.handler.requires_authentication()
            });
    scope_help_path(catalog, &[], &parts).is_some()
        || parts
            .first()
            .is_some_and(|part| part == "help" || part == "?")
        || extension_offline
        || catalog.resolve_command(&[], &parts).is_ok_and(|resolved| {
            // Classify unconditional offline commands before parsing their pipeline,
            // so syntax errors are reported without attempting authentication.
            if !resolved.command.handler.requires_authentication() {
                return true;
            }
            let Ok((line, _)) = split_pipeline(&line) else {
                return false;
            };
            tokenizer_for_resolved(&line, &resolved)
                .is_ok_and(|tokens| resolved.command.handler.can_execute_offline(&tokens))
        })
}

pub async fn execute_offline_line(
    catalog_store: Arc<CatalogStore>,
    line: &str,
) -> Result<CommandOutcome, AppError> {
    diagnostics::command(diagnostics::stage(
        "execute",
        execute_scoped_offline_line(catalog_store, line),
    ))
    .await
}

async fn execute_scoped_offline_line(
    catalog_store: Arc<CatalogStore>,
    line: &str,
) -> Result<CommandOutcome, AppError> {
    let catalog = catalog_store.snapshot();
    let aliases = get_config();
    let expansion = expand_command_aliases(&catalog, &[], &aliases.aliases, line)?;
    let (line, redirect) = prepare_redirect(&catalog, &[], expansion.line())?;
    let mut outcome = execute_offline_line_inner(catalog_store, &catalog, &line).await?;
    outcome.redirect = redirect;
    Ok(outcome)
}

async fn execute_offline_line_inner(
    catalog_store: Arc<CatalogStore>,
    catalog: &CommandCatalog,
    line: &str,
) -> Result<CommandOutcome, AppError> {
    reset_output()?;
    if let Some(help) = statement_help(line)? {
        return render_pipeline_inspection(help);
    }
    let (line, pipeline, pipeline_suffix) = process_filter(line)?;
    let parts = invocation_parts(&line)?;
    if parts.is_empty() {
        return Ok(CommandOutcome::default());
    }

    if is_help_alias(&parts) {
        return render_help_from_catalog(catalog, &[], &parts[1..]);
    }

    if let Some(path) = scope_help_path(catalog, &[], &parts) {
        return render_help_from_catalog(catalog, &[], path);
    }

    if parts
        .first()
        .is_some_and(|part| part == "help" || part == "?")
    {
        if parts
            .iter()
            .skip(1)
            .any(|part| part == "--tree" || part == "-t")
        {
            append_line(catalog.render_tree())?;
            return Ok(CommandOutcome {
                output: take_output()?,
                scope_action: ScopeAction::None,
                ..Default::default()
            });
        }
        return render_help_from_catalog(catalog, &[], &parts[1..]);
    }

    if let Ok(resolved) = catalog.resolve_command(&[], &parts) {
        let tokens = tokenizer_for_resolved(&line, &resolved)?;
        let options = tokens.get_options();
        if options.contains_key("debug") {
            diagnostics::enable();
        }
        set_render_format(render_format(&tokens)?)?;
        if options.contains_key("help") || options.contains_key("h") {
            return render_help_from_catalog(
                catalog,
                &resolved.scope_path,
                &resolved.command_path[resolved.scope_path.len()..],
            );
        }
    }

    let resolved = catalog.resolve_command(&[], &parts)?;
    let tokens = tokenizer_for_resolved(&line, &resolved)?;
    if !resolved.command.handler.can_execute_offline(&tokens) {
        return Err(AppError::CommandNotFound(parts.join(" ")));
    }
    let invocation = CommandInvocation {
        stream_output: false,
        raw_line: line,
        command_index: resolved.command_index,
        command_path: resolved.command_path,
        pipeline,
        pipeline_suffix,
    };
    let ctx = CommandContext {
        config: get_config(),
        services: None,
        catalog: catalog_store,
    };
    resolved.command.handler.execute(ctx, invocation).await
}

pub fn apply_scope_action(session: &SharedReplState, action: &ScopeAction) {
    match action {
        ScopeAction::None => {}
        ScopeAction::Enter(scope) => session.set_scope(scope.clone()),
        ScopeAction::ExitScope => {
            session.exit_scope();
        }
        ScopeAction::ExitRepl => {}
    }
}

pub fn apply_output_state(session: &SharedReplState, output: &OutputSnapshot) {
    session.set_next_page_command(output.next_page_command.clone());
}

// Keep the general HTTP fallback for unfamiliar errors. Only known status and
// reason pairs carry enough information to give submission advice.
fn submission_guidance(status: u16, reason: &str) -> Option<&'static str> {
    Some(match (status, reason) {
        (409, "idempotency_key_conflict") => "This key identifies a different request. Check the original submission before starting new work.",
        (409, "idempotency_key_reserved") => "This submission key is reserved. No new work was created.",
        (409, "legacy_request_unverifiable") => "The server recognized a legacy submission but cannot verify the original request. Inspect the original task before starting new work.",
        (410, "task_details_expired") => "The server recognized the submission but its details expired. No new work was created.",
        (413, "api_capacity_input_bytes" | "api_capacity_output_bytes" | "api_capacity_candidates" | "api_capacity_source_bytes")
        | (422, "api_capacity_deadline_exceeded") => "Reduce the request scope before retrying.",
        (503, "api_capacity_identity_unavailable" | "api_capacity_reconciliation_required"
            | "task_capacity_identity_unavailable" | "task_capacity_reconciliation_required") =>
            "Wait for recovery. Contact an administrator if this persists.",
        (429, "task_capacity_cumulative_work") =>
            "The task work budget is exhausted. Reduce the request or ask an administrator to change the policy.",
        (429, "task_capacity_resident_bytes") =>
            "Wait for retained content to be cleaned up before retrying the same request.",
        (429, "api_capacity_deployment" | "api_capacity_principal" | "task_capacity_deployment"
            | "task_capacity_principal" | "task_capacity_kind" | "task_capacity_principal_kind"
            | "task_capacity_collection" | "task_capacity_internal") =>
            "Wait for capacity. Keep the original payload and idempotency key when retrying a protected request.",
        _ => return None,
    })
}

pub fn render_error(err: AppError) -> OutputSnapshot {
    let json_output = diagnostics::json_output();
    reset_output().expect("reset output buffer for errors");
    if let Some(json) = json_output {
        set_render_format(if json {
            RenderFormat::Json
        } else {
            RenderFormat::Text
        })
        .expect("error format should be set");
    }
    let mut warnings = Vec::new();
    let mut err = err;
    let err = loop {
        match err {
            AppError::UnauthorizedCommand { source, .. } => err = *source,
            AppError::WithWarnings {
                warnings: attached,
                source,
            } => {
                warnings.extend(attached);
                err = *source;
            }
            other => break other,
        }
    };
    for warning in warnings {
        add_warning(warning).expect("attached warning should be added");
    }
    match err {
        AppError::Quiet => {}
        AppError::EntityNotFound(entity) => {
            add_warning(entity).expect("warning should be added");
        }
        AppError::ApiError(api_error) => {
            let message = match (api_error.status(), api_error.api_message()) {
                (Some(status), Some(message)) => {
                    let hint = api_error.api_response().and_then(|response| {
                        submission_guidance(status.as_u16(), response.reason.as_deref()?)
                    });
                    format!("API Error: Status {status} - {}", hint.unwrap_or(message))
                }
                _ => format!("API Error: {api_error}"),
            };
            add_error(message).expect("error should be added");
        }
        other => {
            add_error(other).expect("error should be added");
        }
    }
    take_output().expect("error snapshot should be captured")
}

fn render_help(
    app: &AppRuntime,
    scope: &[String],
    parts: &[String],
) -> Result<CommandOutcome, AppError> {
    reset_output()?;
    let catalog = app.catalog.snapshot();
    render_help_from_catalog(&catalog, scope, parts)
}

fn render_help_from_catalog(
    catalog: &CommandCatalog,
    scope: &[String],
    parts: &[String],
) -> Result<CommandOutcome, AppError> {
    if parts.is_empty() {
        append_line(render_scope_help_with_aliases(catalog, scope))?;
    } else if parts.first().map(String::as_str) == Some("pipe") {
        append_line(catalog.render_pipe_topic_help(parts.get(1).map(String::as_str))?)?;
    } else if parts.first().map(String::as_str) == Some("shell") {
        append_line(catalog.render_shell_topic_help(parts.get(1).map(String::as_str))?)?;
    } else if parts.len() == 1 && parts[0] == "jsonpath" {
        append_line(catalog.render_jsonpath_help())?;
    } else if let Ok(resolved) = catalog.resolve_command(scope, parts) {
        append_line(catalog.render_command_help(&resolved.command_path)?)?;
    } else if let Some(_nested_scope) = catalog.resolve_scope(scope, parts) {
        let mut nested_path = scope.to_vec();
        nested_path.extend_from_slice(parts);
        append_line(render_scope_help_with_aliases(catalog, &nested_path))?;
    } else if scope.is_empty() {
        let config = get_config();
        let Some(command) = parts
            .first()
            .filter(|_| parts.len() == 1)
            .and_then(|name| config.aliases.get(name))
        else {
            return Err(AppError::CommandNotFound(parts.join(" ")));
        };
        let description = config
            .aliases
            .description(&parts[0])
            .map(|description| format!("\n\n{description}"))
            .unwrap_or_default();
        append_line(format!("Alias: {}{description}\n\n  {command}", parts[0]))?;
    } else {
        return Err(AppError::CommandNotFound(parts.join(" ")));
    }

    Ok(CommandOutcome {
        output: take_output()?,
        scope_action: ScopeAction::None,
        ..Default::default()
    })
}

fn render_scope_help_with_aliases(catalog: &CommandCatalog, scope: &[String]) -> String {
    let mut help = catalog.render_scope_help(scope);
    if !scope.is_empty() {
        return help;
    }
    let config = get_config();
    if config.aliases.is_empty() {
        return help;
    }
    help.push_str("\n\nAliases:\n");
    for (name, _) in config.aliases.iter() {
        let description = config
            .aliases
            .description(name)
            .unwrap_or("<no description>");
        help.push_str(&format!("  {name:<16}  {description}\n"));
    }
    help.pop();
    help
}

fn prepare_redirect(
    catalog: &CommandCatalog,
    scope: &[String],
    line: &str,
) -> Result<(String, Option<OutputRedirect>), AppError> {
    let Some(candidate) = split_redirect_candidate(line)? else {
        return Ok((line.to_string(), None));
    };

    if parses_as_command(catalog, scope, &candidate.line) {
        Ok((candidate.line, Some(candidate.redirect)))
    } else {
        Ok((line.to_string(), None))
    }
}

fn parses_as_command(catalog: &CommandCatalog, scope: &[String], line: &str) -> bool {
    let Ok((line, _pipeline)) = split_pipeline(line) else {
        return false;
    };
    let Ok(parts) = invocation_parts(&line) else {
        return false;
    };

    if parts.is_empty() || is_help_alias(&parts) {
        return true;
    }
    if matches!(
        parts.first().map(String::as_str),
        Some("next" | "exit" | "quit" | "..")
    ) {
        return true;
    }
    if catalog.resolve_scope(scope, &parts).is_some() {
        return true;
    }

    let Ok(resolved) = catalog.resolve_command(scope, &parts) else {
        return false;
    };
    tokenizer_for_resolved(&line, &resolved).is_ok()
}

fn render_pipeline_inspection(help: String) -> Result<CommandOutcome, AppError> {
    reset_output()?;
    append_line(help)?;
    Ok(CommandOutcome {
        output: take_output()?,
        ..CommandOutcome::default()
    })
}

fn process_filter(line: &str) -> Result<(String, Vec<PipeStage>, Option<String>), AppError> {
    let (command, pipeline) = split_pipeline(line)?;
    let pipeline_suffix = if pipeline.is_empty() {
        None
    } else {
        Some(line.trim()[command.len()..].trim().to_string())
    };
    set_pipeline(pipeline.clone())?;
    set_pipeline_suffix(pipeline_suffix.clone())?;
    Ok((command, pipeline, pipeline_suffix))
}

fn invocation_parts(line: &str) -> Result<Vec<String>, AppError> {
    split(line).ok_or_else(|| AppError::ParseError("Parsing input failed".to_string()))
}

fn tokenizer_for_resolved(
    line: &str,
    resolved: &ResolvedCommand<'_>,
) -> Result<CommandTokenizer, AppError> {
    let option_defs = resolved
        .command
        .options
        .iter()
        .map(|option| option.to_cli_option())
        .collect::<Vec<_>>();
    CommandTokenizer::new_without_value_source_resolution_at(
        line,
        resolved.command_index,
        &option_defs,
    )
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use serial_test::serial;

    use super::{
        apply_output_state, can_execute_offline, execute_offline_line, invocation_parts,
        is_help_alias, parent_scope_action, prepare_redirect, process_filter, render_error,
        tokenizer_for_resolved,
    };
    use crate::catalog::{CatalogStore, ScopeAction};
    use crate::commands::build_command_catalog;
    use crate::errors::AppError;
    use crate::output::{append_line, reset_output, take_output, OutputSnapshot};
    use crate::redirection::RedirectTarget;
    use crate::repl::SharedReplState;

    #[test]
    #[serial]
    fn structured_search_next_preserves_local_filters_and_projection_across_pages() {
        use std::fs::write;
        use std::time::Duration;

        use hubuum_client::{blocking::Client, MockTransport, Token, TransportResponse};
        use reqwest::StatusCode;
        use serde_json::{from_slice, json, Value};
        use tempfile::tempdir;
        use tokio::runtime::Runtime;

        use super::execute_line;
        use crate::app::AppRuntime;
        use crate::command_line::shell_escape;
        use crate::config::get_config;
        use crate::services::AppServices;

        let transport = MockTransport::default();
        let client = Client::builder_from_url("https://example.invalid")
            .unwrap()
            .with_transport(Arc::new(transport.clone()))
            .build()
            .unwrap()
            .authenticate(Token::new("test"));
        let runtime = Runtime::new().unwrap();
        let services = Arc::new(AppServices::new(
            Arc::new(client),
            runtime.handle().clone(),
            Duration::from_secs(60),
        ));
        let app = Arc::new(AppRuntime::new(
            get_config(),
            services,
            Arc::new(CatalogStore::new(build_command_catalog())),
        ));
        let directory = tempdir().unwrap();
        let query_file = directory.path().join("search query.json");
        let filter = json!({"op": "field", "predicate": {
            "field": "name", "operator": "regex", "value": "^srv|^skip",
        }});
        write(
            &query_file,
            json!({
                "version": 1, "target": {"kind": "object", "class": {"name": "Test Hosts"}},
                "filter": filter,
            })
            .to_string(),
        )
        .unwrap();
        let suffix = r#"| F WHERE name != "skip" | P name AS "Host name""#;

        for source in [
            r#"search --target object --class 'Test Hosts' --where 'name ~ "^srv|^skip"'"#
                .to_string(),
            format!(
                "search --query-file {}",
                shell_escape(query_file.to_str().unwrap())
            ),
        ]
        .into_iter()
        .flat_map(|source| [source.clone(), format!("{source} --stream")])
        {
            let session = SharedReplState::new();
            let initial =
                format!("{source} --limit 2 --cursor='initial cursor' --output json {suffix}");
            for (page, next) in [(1, Some("page 2")), (2, Some("page 3")), (3, None)] {
                let response = json!({
                    "version": 1, "kind": "object", "next": next,
                    "results": [
                        {"kind": "object", "resource": {"id": page, "name": format!("srv-{page}"), "description": "hidden", "hubuum_class_id":1,"collection_id":1,"data":null,"created_at":"2026-10-19T00:00:00Z","updated_at":"2026-10-19T00:00:00Z","revision":1}},
                        {"kind": "object", "resource": {"id": page + 10, "name": "skip", "description": "filtered", "hubuum_class_id":1,"collection_id":1,"data":null,"created_at":"2026-10-19T00:00:00Z","updated_at":"2026-10-19T00:00:00Z","revision":1}},
                    ],
                });
                if source.contains("--stream") {
                    let mut body =
                        "event: started\ndata: {\"version\":1,\"kind\":\"object\"}\n\n".to_string();
                    for result in response["results"].as_array().unwrap() {
                        body.push_str(&format!("event: result\ndata: {result}\n\n"));
                    }
                    body.push_str(&format!(
                        "event: done\ndata: {}\n\n",
                        json!({"version":1,"kind":"object","next":next,"page_limit":2})
                    ));
                    let mut stream = TransportResponse::empty(StatusCode::OK);
                    stream.headers.insert(
                        reqwest::header::CONTENT_TYPE,
                        reqwest::header::HeaderValue::from_static("text/event-stream"),
                    );
                    stream.body = body.into_bytes();
                    transport.push_response(stream);
                } else {
                    transport
                        .push_response(TransportResponse::json(StatusCode::OK, &response).unwrap());
                }
                let line = if page == 1 { initial.as_str() } else { "next" };
                let outcome = runtime
                    .block_on(execute_line(app.clone(), &session, line))
                    .unwrap();
                assert_eq!(
                    outcome.output.semantic[0].value(),
                    &json!([{"Host name": format!("srv-{page}")}]),
                    "{source}, page {page}",
                );
                if let Some(next) = next {
                    let command = outcome.output.next_page_command.as_ref().unwrap();
                    assert!(command.contains(&format!("--cursor '{}'", next)));
                    assert!(command.ends_with(suffix), "{command}");
                    assert_eq!(command.matches(suffix).count(), 1, "{command}");
                    assert!(!command.contains("initial cursor"));
                } else {
                    assert!(outcome.output.next_page_command.is_none());
                }
                apply_output_state(&session, &outcome.output);

                let requests = transport.requests();
                let request = requests.last().unwrap();
                let body: Value = from_slice(request.body()).unwrap();
                let cursor = match page {
                    1 => "initial cursor",
                    2 => "page 2",
                    _ => "page 3",
                };
                assert_eq!(body["cursor"], cursor);
                assert_eq!(body["limit"], 2);
                assert_eq!(body["filter"], filter);
                assert_eq!(body["target"]["class"]["name"], "Test Hosts");
            }
        }
        assert_eq!(transport.requests().len(), 12);
    }

    #[test]
    #[serial]
    fn process_filter_sets_runtime_filter() {
        reset_output().expect("buffer should reset");
        let (line, _pipeline, _pipeline_suffix) =
            process_filter("list | alpha").expect("filter should parse");
        assert_eq!(line, "list");
        append_line("alpha").expect("line should append");
        append_line("beta").expect("line should append");

        let snapshot = take_output().expect("snapshot should capture filtered output");
        assert_eq!(snapshot.lines, vec!["alpha".to_string()]);
    }

    #[test]
    #[serial]
    fn process_filter_applies_multiple_pipe_stages() {
        reset_output().expect("buffer should reset");
        let (line, _pipeline, _pipeline_suffix) =
            process_filter("list | reject beta | sort line desc | head 1")
                .expect("filter should parse");
        assert_eq!(line, "list");
        append_line("alpha").expect("line should append");
        append_line("beta").expect("line should append");
        append_line("gamma").expect("line should append");

        let snapshot = take_output().expect("snapshot should capture filtered output");
        assert_eq!(snapshot.lines, vec!["gamma".to_string()]);
    }

    #[test]
    #[serial]
    fn process_filter_ignores_quoted_pipes() {
        reset_output().expect("buffer should reset");
        let (line, _pipeline, _pipeline_suffix) =
            process_filter("object list --where name equals 'alpha|beta' | beta").expect("filter");
        assert_eq!(line, "object list --where name equals 'alpha|beta'");
        append_line("alpha|beta").expect("line should append");
        append_line("alpha").expect("line should append");

        let snapshot = take_output().expect("snapshot should capture filtered output");
        assert_eq!(snapshot.lines, vec!["alpha|beta".to_string()]);
    }

    #[test]
    #[serial]
    fn process_filter_retains_pipeline_source_for_pagination() {
        reset_output().expect("buffer should reset");
        let (line, pipeline, suffix) =
            process_filter("object list --class Hosts | P Name | S Name")
                .expect("filter should parse");

        assert_eq!(line, "object list --class Hosts");
        assert_eq!(pipeline.len(), 2);
        assert_eq!(suffix.as_deref(), Some("| P Name | S Name"));
    }

    #[test]
    #[serial]
    fn outdated_kernel_example_is_one_valid_object_pipeline() {
        reset_output().expect("buffer should reset");
        let example = include_str!("../examples/aliases/outdated-kernels.hubuum").trim();
        let (command, pipeline, suffix) = process_filter(example).expect("example should parse");
        let catalog = build_command_catalog();
        let parts = invocation_parts(&command).expect("command should tokenize");
        let resolved = catalog
            .resolve_command(&[], &parts)
            .expect("object command should resolve");

        tokenizer_for_resolved(&command, &resolved).expect("object options should parse");
        assert_eq!(pipeline.len(), 1);
        assert!(suffix.is_some_and(|suffix| suffix.starts_with("| JQ ")));
    }

    #[test]
    #[serial]
    fn help_alias_accepts_question_mark() {
        assert!(is_help_alias(&["?".to_string(), "class".to_string()]));
        assert!(is_help_alias(&["help".to_string()]));
        assert!(!is_help_alias(&["?".to_string(), "--tree".to_string()]));
    }

    #[test]
    fn parent_navigation_is_a_noop_at_root() {
        assert_eq!(parent_scope_action(&[]), ScopeAction::None);
        assert_eq!(
            parent_scope_action(&["object".to_string()]),
            ScopeAction::ExitScope
        );
    }

    #[test]
    fn apply_output_state_tracks_next_page_command() {
        let session = SharedReplState::new();
        apply_output_state(
            &session,
            &OutputSnapshot {
                next_page_command: Some("object list --cursor abc".to_string()),
                ..Default::default()
            },
        );
        assert_eq!(
            session.next_page_command().as_deref(),
            Some("object list --cursor abc")
        );

        apply_output_state(&session, &OutputSnapshot::default());
        assert!(session.next_page_command().is_none());
    }

    #[test]
    fn task_wait_resolves_in_the_repl_task_scope() {
        let catalog = build_command_catalog();
        let line = "wait --id 42 --timeout 0 --poll-interval 2";
        let parts = invocation_parts(line).unwrap();
        let resolved = catalog.resolve_command(&["task".into()], &parts).unwrap();
        let tokens = tokenizer_for_resolved(line, &resolved).unwrap();
        let options = tokens.get_options();
        assert_eq!(options["id"], "42");
        assert_eq!(options["timeout"], "0");
        assert_eq!(options["poll-interval"], "2");
    }

    #[test]
    fn submission_fixtures_classify_only_matching_reason_and_status() {
        let fixtures: serde_json::Value = serde_json::from_str(include_str!(
            "../tests/fixtures/task_submission_outcomes.json"
        ))
        .unwrap();
        for (case, phrase) in [
            ("changed_request", "different request"),
            ("reserved_key", "reserved"),
            ("expired_details", "details expired"),
        ] {
            let response = &fixtures[case];
            let status = u16::try_from(response["status"].as_u64().unwrap()).unwrap();
            let reason = response["body"]["reason"].as_str().unwrap();
            assert!(super::submission_guidance(status, reason)
                .unwrap()
                .contains(phrase));
            assert!(super::submission_guidance(400, reason).is_none());
        }
    }

    #[test]
    fn admission_guidance_distinguishes_work_limits_from_temporary_capacity() {
        for (status, reason, expected) in [
            (409, "legacy_request_unverifiable", "cannot verify"),
            (429, "task_capacity_principal_kind", "original payload"),
            (429, "task_capacity_cumulative_work", "Reduce"),
            (429, "task_capacity_resident_bytes", "cleaned up"),
            (422, "api_capacity_deadline_exceeded", "Reduce"),
            (413, "api_capacity_source_bytes", "Reduce"),
            (503, "api_capacity_reconciliation_required", "recovery"),
        ] {
            assert!(super::submission_guidance(status, reason)
                .unwrap()
                .contains(expected));
            assert!(super::submission_guidance(status, "other").is_none());
        }
    }

    #[test]
    fn unfamiliar_and_mismatched_reasons_do_not_trigger_retry_advice() {
        for (status, reason) in [
            (429, "task_capacity_future"),
            (503, "api_capacity_future_identity_unavailable"),
            (413, "task_capacity_principal"),
            (429, "api_capacity_deadline_exceeded"),
            (422, "api_capacity_source_bytes"),
            (410, "legacy_request_unverifiable"),
        ] {
            assert_eq!(super::submission_guidance(status, reason), None);
        }
    }

    #[test]
    #[serial]
    fn render_error_preserves_extension_response_warnings() {
        let snapshot = render_error(
            AppError::ExtensionCommand {
                pack: "demo".to_string(),
                command: "run".to_string(),
                code: "expected_failure".to_string(),
                message: "fixture failed".to_string(),
                details: String::new(),
            }
            .with_warnings(vec!["partial work was retained".to_string()]),
        );

        assert_eq!(snapshot.warnings, ["partial work was retained"]);
        assert_eq!(snapshot.errors.len(), 1);
        assert!(snapshot.errors[0].contains("fixture failed"));
    }

    #[test]
    fn offline_command_detection_is_limited_to_catalog_and_config_inspection() {
        let catalog = build_command_catalog();
        assert!(can_execute_offline(&catalog, "help --tree"));
        assert!(can_execute_offline(
            &catalog,
            "config show --key server.hostname"
        ));
        assert!(can_execute_offline(&catalog, "config paths"));
        assert!(can_execute_offline(&catalog, "theme list"));
        assert!(can_execute_offline(&catalog, "theme preview hubuum-dark"));
        assert!(can_execute_offline(&catalog, "auth providers"));
        assert!(can_execute_offline(&catalog, "metrics"));
        assert!(can_execute_offline(
            &catalog,
            "metrics --path /internal/metrics"
        ));
        assert!(can_execute_offline(&catalog, "version"));
        assert!(can_execute_offline(&catalog, "version --server"));
        assert!(can_execute_offline(&catalog, "self-update"));
        assert!(can_execute_offline(&catalog, "self-update --check"));
        for command in [
            "config set --key self_update.enabled --value false",
            "config set -k self_update.check_on_startup -v true",
            "config unset --key=self_update.enabled",
            "config unset -k self_update.check_on_startup",
            "config set --key self_update.enabled --value false | select key",
        ] {
            assert!(can_execute_offline(&catalog, command), "{command}");
        }
        assert!(can_execute_offline(&catalog, "extension doctor"));
        assert!(can_execute_offline(&catalog, "extension unknown command"));
        assert!(!can_execute_offline(&catalog, "theme use hubuum-dark"));
        assert!(!can_execute_offline(
            &catalog,
            "config set --key server.hostname --value localhost"
        ));
        assert!(!can_execute_offline(&catalog, "object list --limit 5"));
        assert!(!can_execute_offline(
            &catalog,
            "config set --key output.theme --value self_update.enabled"
        ));
    }

    #[tokio::test]
    #[serial]
    async fn offline_unknown_commands_include_catalog_suggestion() {
        let catalog = Arc::new(CatalogStore::new(build_command_catalog()));
        let err = execute_offline_line(catalog, "clas list")
            .await
            .expect_err("mistyped offline command should fail");

        assert!(err.to_string().contains("Did you mean 'class'?"));
    }

    #[tokio::test]
    #[serial]
    async fn offline_command_help_does_not_execute_the_command() {
        let catalog = Arc::new(CatalogStore::new(build_command_catalog()));
        let outcome = execute_offline_line(catalog, "metrics --help")
            .await
            .expect("offline command help should render without a server");

        assert!(outcome
            .output
            .lines
            .iter()
            .any(|line| line.contains("Fetch Prometheus server metrics")));
    }

    #[tokio::test]
    #[serial]
    async fn offline_redirect_is_attached_and_removed_from_command() {
        let catalog = Arc::new(CatalogStore::new(build_command_catalog()));
        let outcome = execute_offline_line(catalog, "help > help.txt")
            .await
            .expect("offline redirect should execute");

        assert_eq!(
            outcome.redirect.as_ref().map(|redirect| &redirect.target),
            Some(&RedirectTarget::File(PathBuf::from("help.txt")))
        );
        assert!(outcome
            .output
            .lines
            .iter()
            .any(|line| line.contains("Commands:")));
    }

    #[test]
    fn redirect_detection_does_not_consume_filter_operator() {
        let catalog = build_command_catalog();
        let (line, redirect) = prepare_redirect(&catalog, &[], "object list --where age > 3")
            .expect("redirect preparation should succeed");

        assert_eq!(line, "object list --where age > 3");
        assert!(redirect.is_none());
    }

    #[test]
    fn redirect_detection_does_not_consume_embedded_pipeline_comparison() {
        let catalog = build_command_catalog();
        let command = "object list | F age>3";
        let (line, redirect) =
            prepare_redirect(&catalog, &[], command).expect("redirect preparation should succeed");

        assert_eq!(line, command);
        assert!(redirect.is_none());
    }

    #[test]
    fn redirect_detection_accepts_redirect_after_embedded_pipeline_comparison() {
        let catalog = build_command_catalog();
        let (line, redirect) = prepare_redirect(&catalog, &[], "object list | F age>3 > out.json")
            .expect("redirect preparation should succeed");

        assert_eq!(line, "object list | F age>3");
        assert_eq!(
            redirect.as_ref().map(|redirect| &redirect.target),
            Some(&RedirectTarget::File(PathBuf::from("out.json")))
        );
    }

    #[test]
    fn redirect_detection_accepts_redirect_after_filter_operator() {
        let catalog = build_command_catalog();
        let (line, redirect) =
            prepare_redirect(&catalog, &[], "object list --where age > 3 > out.json")
                .expect("redirect preparation should succeed");

        assert_eq!(line, "object list --where age > 3");
        assert_eq!(
            redirect.as_ref().map(|redirect| &redirect.target),
            Some(&RedirectTarget::File(PathBuf::from("out.json")))
        );
    }

    #[test]
    fn redirect_detection_does_not_resolve_value_sources() {
        let catalog = build_command_catalog();
        let command = "import submit --http file:///definitely/not/read.json > import-result.json";
        let (line, redirect) =
            prepare_redirect(&catalog, &[], command).expect("redirect should be recognized");

        assert_eq!(
            line,
            "import submit --http file:///definitely/not/read.json"
        );
        assert_eq!(
            redirect.as_ref().map(|redirect| &redirect.target),
            Some(&RedirectTarget::File(PathBuf::from("import-result.json")))
        );
    }

    #[test]
    #[serial]
    fn process_filter_supports_inversion() {
        reset_output().expect("buffer should reset");
        let (line, _, _) = process_filter("list | !alpha").expect("filter should parse");
        assert_eq!(line, "list");
        append_line("alpha").expect("line should append");
        append_line("beta").expect("line should append");

        let snapshot = take_output().expect("snapshot should capture filtered output");
        assert_eq!(snapshot.lines, vec!["beta".to_string()]);
    }

    #[test]
    #[serial]
    fn process_filter_clears_previous_filter_on_plain_line() {
        reset_output().expect("buffer should reset");
        process_filter("list | alpha").expect("filter should parse");
        process_filter("list").expect("plain line should clear filter");
        append_line("alpha").expect("line should append");
        append_line("beta").expect("line should append");

        let snapshot = take_output().expect("snapshot should capture output");
        assert_eq!(
            snapshot.lines,
            vec!["alpha".to_string(), "beta".to_string()]
        );
    }
}
