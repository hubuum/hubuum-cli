use cli_command_derive::CommandArgs;
use hubuum_client::ApiError;
use serde::{Deserialize, Serialize};

use super::builder::{catalog_command, CommandDocs};
use super::{
    build_list_query, desired_format, normalize_server_page_size, option_or_pos, render_list_page,
    render_task_record, response_format, CliCommand, PageSelection,
};
use crate::autocomplete::{task_event_sort, task_kinds, task_statuses, task_where};
use crate::catalog::{CommandCatalogBuilder, CommandEffects};
use crate::errors::{AppError, ReauthenticationRetry};
use crate::formatting::OutputFormatter;
use crate::models::OutputFormat;
use crate::output::{append_json_line, append_line};
use crate::services::{AppServices, ListTasksInput, TaskDiscovery, TaskLookupInput, WaitTaskInput};
use crate::tokenizer::CommandTokenizer;

pub(crate) fn register_commands(builder: &mut CommandCatalogBuilder) {
    builder
        .add_command(
            &["task"],
            catalog_command(
                "cancel",
                TaskCancel::default(),
                CommandDocs {
                    about: Some("Request task cancellation; use task show to monitor cleanup"),
                    ..CommandDocs::default()
                },
            ),
        )
        .add_command(
            &["task"],
            catalog_command(
                "show",
                TaskShow::default(),
                CommandDocs {
                    about: Some("Show task details"),
                    ..CommandDocs::default()
                },
            ),
        )
        .add_command(
            &["task"],
            catalog_command(
                "wait",
                TaskWait::default(),
                CommandDocs {
                    about: Some(
                        "Resume waiting for a task. A local timeout leaves server work running.",
                    ),
                    ..CommandDocs::default()
                },
            ),
        )
        .add_command(
            &["task"],
            catalog_command(
                "events",
                TaskEvents::default(),
                CommandDocs {
                    about: Some("List task events"),
                    ..CommandDocs::default()
                },
            ),
        )
        .add_command(
            &["task"],
            catalog_command(
                "queue",
                TaskQueue::default(),
                CommandDocs {
                    about: Some("Show task queue state"),
                    ..CommandDocs::default()
                },
            ),
        )
        .add_command(
            &["task"],
            catalog_command(
                "list",
                TaskList::default(),
                CommandDocs {
                    about: Some("List tasks"),
                    ..CommandDocs::default()
                },
            ),
        )
        .add_command(
            &["task"],
            catalog_command(
                "output",
                TaskOutputCmd::default(),
                CommandDocs {
                    about: Some("Show task output"),
                    ..CommandDocs::default()
                },
            ),
        );
}

#[derive(Debug, Serialize, Deserialize, Clone, CommandArgs, Default)]
pub struct TaskShow {
    #[option(short = "i", long = "id", help = "Task ID")]
    pub id: Option<TaskLookupInput>,
}

impl CliCommand for TaskShow {
    const REAUTHENTICATION_RETRY: ReauthenticationRetry = ReauthenticationRetry::Safe;
    const EFFECTS: CommandEffects = CommandEffects::ReadOnly;

    fn execute(&self, services: &AppServices, tokens: &CommandTokenizer) -> Result<(), AppError> {
        let mut query = Self::parse_tokens(tokens)?;
        query.id = option_or_pos(query.id, tokens, 0, "id")?;
        let task = services.gateway().task(
            query
                .id
                .ok_or_else(|| AppError::MissingOptions(vec!["id".to_string()]))?,
        )?;

        render_task_record(tokens, &task)
    }
}

#[derive(Debug, Serialize, Deserialize, Clone, CommandArgs, Default)]
pub struct TaskWait {
    #[option(short = "i", long = "id", help = "Task ID")]
    pub id: Option<TaskLookupInput>,
    #[option(
        long = "timeout",
        help = "Local timeout in seconds (default 300, zero checks once)"
    )]
    pub timeout: Option<u64>,
    #[option(
        long = "poll-interval",
        help = "Seconds between checks (default 1, minimum 1)"
    )]
    pub poll_interval: Option<u64>,
}

impl CliCommand for TaskWait {
    const REAUTHENTICATION_RETRY: ReauthenticationRetry = ReauthenticationRetry::Safe;
    const EFFECTS: CommandEffects = CommandEffects::ReadOnly;

    fn execute(&self, services: &AppServices, tokens: &CommandTokenizer) -> Result<(), AppError> {
        let query = Self::parse_tokens(tokens)?;
        let task = super::required_option_or_pos(query.id, tokens, 0, "id")?;
        if query.poll_interval == Some(0) {
            return Err(AppError::InvalidOption(
                "Poll interval must be at least one second".into(),
            ));
        }
        let result = services.gateway().wait_task(WaitTaskInput {
            task,
            timeout_secs: Some(query.timeout.unwrap_or(300)),
            poll_interval_secs: Some(query.poll_interval.unwrap_or(1)),
        })?;
        if !result.0.status.is_success() {
            return Err(ApiError::TaskUnsuccessful {
                task_id: task.id(),
                status: result.0.status,
            }
            .into());
        }
        render_task_record(tokens, &result)
    }
}

#[derive(Debug, Serialize, Deserialize, Clone, CommandArgs, Default)]
pub struct TaskEvents {
    #[option(short = "i", long = "id", help = "Task ID")]
    pub id: Option<TaskLookupInput>,
    #[option(
        long = "sort",
        help = "Sort clause: 'field asc|desc'",
        nargs = 2,
        autocomplete = "task_event_sort"
    )]
    pub sort_clauses: Vec<String>,
    #[option(long = "limit", help = "Page size (server maximum: 250)")]
    pub limit: Option<usize>,
    #[option(long = "cursor", help = "Cursor for the next result page")]
    pub cursor: Option<String>,
    #[option(
        long = "include-total",
        help = "Request the exact matching count",
        flag = "true"
    )]
    pub include_total: Option<bool>,
    #[option(
        long = "all",
        help = "Fetch and buffer all result pages before applying pipelines",
        flag = "true"
    )]
    pub all: Option<bool>,
}

impl CliCommand for TaskEvents {
    const REAUTHENTICATION_RETRY: ReauthenticationRetry = ReauthenticationRetry::Safe;
    const EFFECTS: CommandEffects = CommandEffects::ReadOnly;

    fn execute(&self, services: &AppServices, tokens: &CommandTokenizer) -> Result<(), AppError> {
        let mut query = Self::parse_tokens(tokens)?;
        query.id = option_or_pos(query.id, tokens, 0, "id")?;
        let list_query = build_list_query(
            &[],
            &query.sort_clauses,
            query.limit,
            query.cursor,
            query.include_total.unwrap_or(false),
            [],
        )?
        .page_selection(PageSelection::from_all(query.all.unwrap_or(false)));
        let events = services.gateway().task_events(
            query
                .id
                .ok_or_else(|| AppError::MissingOptions(vec!["id".to_string()]))?,
            &list_query,
        )?;
        render_list_page(tokens, &events)
    }
}

#[derive(Debug, Serialize, Deserialize, Clone, CommandArgs, Default)]
pub struct TaskQueue {}

impl CliCommand for TaskQueue {
    const REAUTHENTICATION_RETRY: ReauthenticationRetry = ReauthenticationRetry::Safe;
    const EFFECTS: CommandEffects = CommandEffects::ReadOnly;

    fn execute(&self, services: &AppServices, tokens: &CommandTokenizer) -> Result<(), AppError> {
        let state = services.gateway().task_queue_state()?;

        match desired_format(tokens)? {
            OutputFormat::Json => append_json_line(&state)?,
            OutputFormat::Text => state.format_noreturn()?,
        }

        Ok(())
    }
}

#[derive(Debug, Serialize, Deserialize, Clone, CommandArgs, Default)]
pub struct TaskList {
    #[option(
        long = "where",
        help = "Task discovery: field equals value (repeatable)",
        nargs = 3,
        autocomplete = "task_where"
    )]
    pub where_clauses: Vec<String>,
    #[option(
        long = "kind",
        help = "Filter by task kind",
        autocomplete = "task_kinds"
    )]
    pub kind: Option<String>,
    #[option(
        long = "status",
        help = "Filter by task statuses (comma-separated)",
        autocomplete = "task_statuses"
    )]
    pub status: Option<String>,
    #[option(long = "limit", help = "Page size (server maximum: 250)")]
    pub limit: Option<usize>,
    #[option(long = "cursor", help = "Cursor for the next result page")]
    pub cursor: Option<String>,
    #[option(
        long = "include-total",
        help = "Request the exact matching count",
        flag = "true"
    )]
    pub include_total: Option<bool>,
    #[option(
        long = "all",
        help = "Fetch and buffer all result pages before applying pipelines",
        flag = "true"
    )]
    pub all: Option<bool>,
}

impl CliCommand for TaskList {
    const REAUTHENTICATION_RETRY: ReauthenticationRetry = ReauthenticationRetry::Safe;
    const EFFECTS: CommandEffects = CommandEffects::ReadOnly;

    fn execute(&self, services: &AppServices, tokens: &CommandTokenizer) -> Result<(), AppError> {
        let query = Self::parse_tokens(tokens)?;
        let tasks = services.gateway().list_tasks(ListTasksInput {
            discovery: TaskDiscovery::parse(&query.where_clauses)?,
            kind: query.kind,
            status: query.status,
            limit: normalize_server_page_size(query.limit)?,
            cursor: query.cursor,
            include_total: query.include_total.unwrap_or(false),
            page_selection: PageSelection::from_all(query.all.unwrap_or(false)),
        })?;
        render_list_page(tokens, &tasks)
    }
}

#[derive(Debug, Serialize, Deserialize, Clone, CommandArgs, Default)]
pub struct TaskOutputCmd {
    #[option(short = "i", long = "id", help = "Task ID")]
    pub id: Option<TaskLookupInput>,
}

impl CliCommand for TaskOutputCmd {
    const REAUTHENTICATION_RETRY: ReauthenticationRetry = ReauthenticationRetry::Safe;
    const EFFECTS: CommandEffects = CommandEffects::ReadOnly;

    fn execute(&self, services: &AppServices, tokens: &CommandTokenizer) -> Result<(), AppError> {
        let mut query = Self::parse_tokens(tokens)?;
        query.id = option_or_pos(query.id, tokens, 0, "id")?;
        let task_id = query
            .id
            .ok_or_else(|| AppError::MissingOptions(vec!["id".to_string()]))?;
        let output = services.gateway().task_output(task_id)?;

        match response_format(tokens)? {
            OutputFormat::Json => append_json_line(&output)?,
            OutputFormat::Text => {
                for line in output.render_lines() {
                    append_line(line)?;
                }
            }
        }

        Ok(())
    }
}

#[derive(Debug, Serialize, Deserialize, Clone, CommandArgs, Default)]
pub struct TaskCancel {
    #[option(short = "i", long = "id", help = "Task ID")]
    pub id: Option<TaskLookupInput>,
    #[option(
        long = "reason",
        help = "Cancellation reason (nonblank, single line, at most 512 bytes)"
    )]
    pub reason: Option<String>,
    #[option(
        long = "expected-status",
        help = "Cancel only if the task still has this status",
        autocomplete = "task_statuses"
    )]
    pub expected_status: Option<String>,
}

impl CliCommand for TaskCancel {
    fn execute(&self, services: &AppServices, tokens: &CommandTokenizer) -> Result<(), AppError> {
        let query = Self::parse_tokens(tokens)?;
        let id = super::required_option_or_pos(query.id, tokens, 0, "id")?;
        let task =
            services
                .gateway()
                .cancel_task(id, query.reason, query.expected_status.as_deref())?;
        render_task_record(tokens, &task)
    }
}
