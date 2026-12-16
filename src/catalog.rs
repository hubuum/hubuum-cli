use std::any::TypeId;
use std::collections::BTreeMap;
use std::fmt::{Debug, Formatter, Result as FmtResult};
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use hubuum_filter::PipeStage;

use crate::commands::{AutoCompleter, CliOption};
use crate::config::AppConfig;
use crate::errors::{AppError, ReauthenticationRetry};
use crate::extensions::ExtensionRegistry;
use crate::list_query::{completion_operators, FilterOperatorProfile};
use crate::output::OutputSnapshot;
use crate::pipe_help::{help_topics, topic_help, verb_summaries};
use crate::redirection::OutputRedirect;
use crate::services::filter_specs_for_command_path;
use crate::services::AppServices;
use crate::suggestions::did_you_mean_message;
use crate::terminal::terminal_width;
use crate::theme::{paint, paint_command, ThemeRole};
use crate::tokenizer::CommandTokenizer;

#[derive(Debug, Clone)]
pub struct OptionSpec {
    pub name: String,
    pub short: Option<String>,
    pub long: Option<String>,
    pub help: String,
    pub field_type_help: String,
    pub field_type: TypeId,
    pub required: bool,
    pub flag: bool,
    pub greedy: bool,
    pub nargs: Option<usize>,
    pub repeatable: bool,
    pub value_source: bool,
    pub completion: CompletionSpec,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandEffects {
    ReadOnly,
    Mutating,
}

impl CommandEffects {
    pub fn may_mutate(self) -> bool {
        self == Self::Mutating
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::Mutating => "mutating",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkflowValueType {
    Text,
    Integer,
    Number,
    Boolean,
    Json,
}

impl WorkflowValueType {
    fn from_option(option: &OptionSpec) -> Self {
        if option.flag {
            return Self::Boolean;
        }
        let field_type = option.field_type_help.to_ascii_lowercase().replace(' ', "");
        let scalar_type = field_type
            .strip_prefix("option<")
            .and_then(|value| value.strip_suffix('>'))
            .or_else(|| {
                field_type
                    .strip_prefix("vec<")
                    .and_then(|value| value.strip_suffix('>'))
            })
            .unwrap_or(&field_type);
        match scalar_type {
            "bool" | "boolean" | "flag" => Self::Boolean,
            "i8" | "i16" | "i32" | "i64" | "i128" | "isize" | "u8" | "u16" | "u32" | "u64"
            | "u128" | "usize" | "integer" => Self::Integer,
            "f32" | "f64" | "number" => Self::Number,
            "serde_json::value::value" | "serde_json::value" | "value" | "json" => Self::Json,
            _ => Self::Text,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Text => "string",
            Self::Integer => "integer",
            Self::Number => "number",
            Self::Boolean => "boolean",
            Self::Json => "json",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkflowCardinality {
    One,
    Repeated,
    Fixed(usize),
    RepeatedFixed(usize),
}

impl WorkflowCardinality {
    pub fn kind(self) -> &'static str {
        match self {
            Self::One => "one",
            Self::Repeated => "repeated",
            Self::Fixed(_) => "fixed",
            Self::RepeatedFixed(_) => "repeated_fixed",
        }
    }

    pub fn group_size(self) -> Option<usize> {
        match self {
            Self::Fixed(count) | Self::RepeatedFixed(count) => Some(count),
            Self::One | Self::Repeated => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct WorkflowInputContract {
    id: String,
    option_index: usize,
    value_type: WorkflowValueType,
    cardinality: WorkflowCardinality,
    required: bool,
    flag: bool,
}

impl WorkflowInputContract {
    fn new(option_index: usize, option: &OptionSpec) -> Self {
        let id = option
            .long
            .as_deref()
            .map(|long| long.trim_start_matches('-').to_string())
            .unwrap_or_else(|| option.name.clone());
        let cardinality = match (option.repeatable, option.nargs) {
            (true, Some(count)) => WorkflowCardinality::RepeatedFixed(count),
            (false, Some(count)) => WorkflowCardinality::Fixed(count),
            (true, None) => WorkflowCardinality::Repeated,
            (false, None) => WorkflowCardinality::One,
        };
        Self {
            id,
            option_index,
            value_type: WorkflowValueType::from_option(option),
            cardinality,
            required: option.required,
            flag: option.flag,
        }
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn value_type(&self) -> WorkflowValueType {
        self.value_type
    }

    pub fn cardinality(&self) -> WorkflowCardinality {
        self.cardinality
    }

    pub fn required(&self) -> bool {
        self.required
    }

    pub fn flag(&self) -> bool {
        self.flag
    }
}

#[derive(Debug, Clone)]
pub struct WorkflowCommandContract {
    command_id: String,
    inputs: Vec<WorkflowInputContract>,
    input_indices: BTreeMap<String, usize>,
    effects: CommandEffects,
}

impl WorkflowCommandContract {
    fn new(command_id: String, options: &[OptionSpec], effects: CommandEffects) -> Self {
        let mut inputs = Vec::with_capacity(options.len());
        let mut input_indices = BTreeMap::new();
        for (index, option) in options.iter().enumerate() {
            let input = WorkflowInputContract::new(index, option);
            if ["help", "json", "output", "table-headers"].contains(&input.id.as_str()) {
                continue;
            }
            let id = input.id.clone();
            assert!(
                input_indices.insert(id.clone(), inputs.len()).is_none(),
                "command '{command_id}' exposes duplicate workflow input id '{id}'"
            );
            inputs.push(input);
        }
        Self {
            command_id,
            inputs,
            input_indices,
            effects,
        }
    }

    pub fn command_id(&self) -> &str {
        &self.command_id
    }

    pub fn input(&self, id: &str) -> Option<&WorkflowInputContract> {
        self.input_indices
            .get(id)
            .and_then(|index| self.inputs.get(*index))
    }

    pub fn inputs(&self) -> impl Iterator<Item = &WorkflowInputContract> {
        self.inputs.iter()
    }

    pub fn effects(&self) -> CommandEffects {
        self.effects
    }
}

#[derive(Debug, Clone)]
pub enum CompletionSpec {
    None,
    Dynamic(AutoCompleter),
    Static(Vec<String>),
}

#[derive(Debug, Clone, Default)]
pub struct ScopeSpec {
    help: Option<String>,
    pub name: String,
    pub commands: BTreeMap<String, CommandSpec>,
    pub scopes: BTreeMap<String, ScopeSpec>,
}

#[derive(Clone)]
pub struct CommandSpec {
    pub name: String,
    pub about: Option<String>,
    pub long_about: Option<String>,
    pub examples: Option<String>,
    pub options: Vec<OptionSpec>,
    pub reauthentication_retry: ReauthenticationRetry,
    pub handler: Arc<dyn AsyncCommandHandler>,
    workflow_contract: WorkflowCommandContract,
}

impl CommandSpec {
    pub fn new(
        name: impl Into<String>,
        options: Vec<OptionSpec>,
        reauthentication_retry: ReauthenticationRetry,
        effects: CommandEffects,
        handler: Arc<dyn AsyncCommandHandler>,
    ) -> Self {
        let name = name.into();
        Self {
            workflow_contract: WorkflowCommandContract::new(name.clone(), &options, effects),
            name,
            about: None,
            long_about: None,
            examples: None,
            options,
            reauthentication_retry,
            handler,
        }
    }

    pub fn workflow_contract(&self) -> &WorkflowCommandContract {
        &self.workflow_contract
    }

    pub fn workflow_input_option(&self, input: &WorkflowInputContract) -> &OptionSpec {
        &self.options[input.option_index]
    }

    fn refresh_workflow_contract(&mut self, command_id: String) {
        self.workflow_contract =
            WorkflowCommandContract::new(command_id, &self.options, self.workflow_contract.effects);
    }
}

impl Debug for CommandSpec {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        f.debug_struct("CommandSpec")
            .field("name", &self.name)
            .field("about", &self.about)
            .field("long_about", &self.long_about)
            .field("examples", &self.examples)
            .field("options", &self.options)
            .field("reauthentication_retry", &self.reauthentication_retry)
            .field("workflow_contract", &self.workflow_contract)
            .finish()
    }
}

#[async_trait]
pub trait AsyncCommandHandler: Send + Sync {
    async fn execute(
        &self,
        ctx: CommandContext,
        invocation: CommandInvocation,
    ) -> Result<CommandOutcome, AppError>;

    fn requires_authentication(&self) -> bool {
        true
    }
    fn can_execute_offline(&self, _tokens: &CommandTokenizer) -> bool {
        !self.requires_authentication()
    }
}

#[derive(Clone)]
pub struct CommandCatalog {
    root: ScopeSpec,
    extensions: Arc<ExtensionRegistry>,
}

#[derive(Clone)]
pub struct CommandContext {
    pub config: Arc<AppConfig>,
    pub services: Option<Arc<AppServices>>,
    pub catalog: Arc<CatalogStore>,
}

#[derive(Debug, Clone)]
pub struct CommandInvocation {
    pub stream_output: bool,
    pub raw_line: String,
    pub command_index: usize,
    pub command_path: Vec<String>,
    pub pipeline: Vec<PipeStage>,
    pub pipeline_suffix: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct CommandOutcome {
    pub output: OutputSnapshot,
    pub redirect: Option<OutputRedirect>,
    pub scope_action: ScopeAction,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ScopeAction {
    #[default]
    None,
    Enter(Vec<String>),
    ExitScope,
    ExitRepl,
}

#[derive(Default)]
pub struct CommandCatalogBuilder {
    root: ScopeSpec,
    extensions: Arc<ExtensionRegistry>,
}

pub struct CatalogStore {
    current: RwLock<Arc<CommandCatalog>>,
}

impl CatalogStore {
    pub fn new(catalog: CommandCatalog) -> Self {
        Self {
            current: RwLock::new(Arc::new(catalog)),
        }
    }

    pub fn snapshot(&self) -> Arc<CommandCatalog> {
        self.current
            .read()
            .expect("catalog lock should not be poisoned")
            .clone()
    }

    pub fn replace(&self, catalog: CommandCatalog) {
        *self
            .current
            .write()
            .expect("catalog lock should not be poisoned") = Arc::new(catalog);
    }
}

impl ScopeSpec {
    fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            help: None,
            commands: BTreeMap::new(),
            scopes: BTreeMap::new(),
        }
    }
}

impl CommandCatalogBuilder {
    pub fn new() -> Self {
        Self {
            root: ScopeSpec::new("root"),
            extensions: Arc::new(ExtensionRegistry::default()),
        }
    }

    pub fn set_extensions(&mut self, extensions: Arc<ExtensionRegistry>) -> &mut Self {
        self.extensions = extensions;
        self
    }

    pub fn extensions(&self) -> &ExtensionRegistry {
        self.extensions.as_ref()
    }

    pub fn add_command(&mut self, path: &[&str], mut command: CommandSpec) -> &mut Self {
        let command_id = path
            .iter()
            .copied()
            .chain(std::iter::once(command.name.as_str()))
            .collect::<Vec<_>>()
            .join(" ");
        command.refresh_workflow_contract(command_id);
        let mut current = &mut self.root;
        for segment in path {
            current = current
                .scopes
                .entry((*segment).to_string())
                .or_insert_with(|| ScopeSpec::new(*segment));
        }
        current.commands.insert(command.name.clone(), command);
        self
    }

    pub fn set_scope_help(&mut self, path: &[&str], help: impl Into<String>) -> &mut Self {
        let mut current = &mut self.root;
        for segment in path {
            current = current
                .scopes
                .entry((*segment).to_string())
                .or_insert_with(|| ScopeSpec::new(*segment));
        }
        current.help = Some(help.into());
        self
    }

    pub fn command(&self, path: &[String]) -> Option<&CommandSpec> {
        let (name, scope) = path.split_last()?;
        let mut current = &self.root;
        for segment in scope {
            current = current.scopes.get(segment)?;
        }
        current.commands.get(name)
    }

    pub fn build(self) -> CommandCatalog {
        CommandCatalog {
            root: self.root,
            extensions: self.extensions,
        }
    }
}

impl CommandCatalog {
    pub fn extensions(&self) -> &ExtensionRegistry {
        self.extensions.as_ref()
    }
    pub fn scope(&self, path: &[String]) -> Option<&ScopeSpec> {
        let mut current = &self.root;
        for segment in path {
            current = current.scopes.get(segment)?;
        }
        Some(current)
    }

    pub fn command(&self, path: &[String]) -> Option<&CommandSpec> {
        let (name, scope) = path.split_last()?;
        self.scope(scope)?.commands.get(name)
    }

    pub fn resolve_command<'a>(
        &'a self,
        scope: &[String],
        parts: &[String],
    ) -> Result<ResolvedCommand<'a>, AppError> {
        if parts.is_empty() {
            return Err(AppError::CommandNotFound("No command".to_string()));
        }

        let current_scope = self
            .scope(scope)
            .ok_or_else(|| AppError::CommandNotFound(scope.join(" ")))?;

        let mut effective_scope = scope.to_vec();
        let mut traversed = current_scope;

        for (command_index, part) in parts.iter().enumerate() {
            if let Some(next_scope) = traversed.scopes.get(part) {
                effective_scope.push(part.clone());
                traversed = next_scope;
                continue;
            }

            if let Some(command) = traversed.commands.get(part) {
                let mut command_path = effective_scope.clone();
                command_path.push(part.clone());
                return Ok(ResolvedCommand {
                    scope_path: effective_scope,
                    command_path,
                    command_index,
                    command,
                });
            }

            let message = command_not_found_message(part, traversed);
            return Err(AppError::CommandNotFound(message));
        }

        Err(AppError::CommandNotFound(parts.join(" ")))
    }

    pub fn resolve_scope<'a>(
        &'a self,
        scope: &[String],
        parts: &[String],
    ) -> Option<&'a ScopeSpec> {
        let mut current = self.scope(scope)?;
        for part in parts {
            current = current.scopes.get(part)?;
        }
        Some(current)
    }

    pub fn list_words(&self, scope: &[String]) -> Vec<String> {
        let Some(scope_spec) = self.scope(scope) else {
            return Vec::new();
        };

        scope_spec
            .scopes
            .keys()
            .chain(scope_spec.commands.keys())
            .cloned()
            .collect()
    }

    pub fn render_scope_help(&self, scope: &[String]) -> String {
        let Some(scope_spec) = self.scope(scope) else {
            return String::new();
        };

        let mut lines = Vec::new();
        let title = if scope.is_empty() {
            format!("Available commands ({})", scope_spec.name)
        } else {
            format!("Scope: {}", scope.join(" "))
        };
        lines.push(paint(ThemeRole::Title, title));

        if !scope_spec.scopes.is_empty() {
            lines.push(String::new());
            lines.push(paint(ThemeRole::Title, "Scopes:"));
            let name_width = scope_spec
                .scopes
                .keys()
                .map(String::len)
                .max()
                .unwrap_or(0)
                .max(16);
            for (scope_name, nested_scope) in &scope_spec.scopes {
                let summary = scope_command_summary(nested_scope);
                if summary.is_empty() {
                    lines.push(format!("  {scope_name}"));
                } else {
                    lines.extend(render_scope_summary(scope_name, &summary, name_width));
                }
            }
        }

        if !scope_spec.commands.is_empty() {
            lines.push(String::new());
            lines.push(paint(ThemeRole::Title, "Commands:"));
            let command_width = scope_spec
                .commands
                .keys()
                .map(String::len)
                .max()
                .unwrap_or(0)
                .max(16);
            for command in scope_spec.commands.values() {
                let about = command.about.clone().unwrap_or_default();
                if about.is_empty() {
                    lines.push(format!("  {}", command.name));
                } else {
                    lines.push(format!("  {:<command_width$}  {}", command.name, about));
                }
            }
        }

        if let Some(help) = &scope_spec.help {
            lines.push(String::new());
            lines.push(help.clone());
        }

        lines.push(String::new());
        lines.extend(render_pipe_help_lines());

        lines.push(String::new());
        lines.extend(render_shell_help_lines());

        lines.push(String::new());
        lines.push(paint(ThemeRole::Title, "JSONPath:"));
        lines.push(format!(
            "  Use {} for object data selection syntax and examples.",
            paint_command("help jsonpath")
        ));

        lines.join("\n")
    }

    pub fn render_tree(&self) -> String {
        let mut lines = Vec::new();
        render_tree_scope(&self.root, "", &mut lines);
        lines.join("\n")
    }

    pub fn render_command_help(&self, command_path: &[String]) -> Result<String, AppError> {
        if command_path.is_empty() {
            return Err(AppError::CommandNotFound("".to_string()));
        }
        let scope = &command_path[..command_path.len() - 1];
        let name = &command_path[command_path.len() - 1];
        let scope_spec = self
            .scope(scope)
            .ok_or_else(|| AppError::CommandNotFound(scope.join(" ")))?;
        let command = scope_spec
            .commands
            .get(name)
            .ok_or_else(|| AppError::CommandNotFound(name.clone()))?;

        let mut help = String::new();
        help.push_str(&paint(ThemeRole::Title, command_path.join(" ")));
        if let Some(about) = &command.about {
            help.push_str(" - ");
            help.push_str(about);
        }
        help.push_str("\n\n");

        if let Some(long_about) = &command.long_about {
            help.push_str(long_about);
            help.push_str("\n\n");
        }

        if !command.options.is_empty() {
            help.push_str(&paint(ThemeRole::Title, "Options:"));
            help.push('\n');
            for option in &command.options {
                let mut names = Vec::new();
                if let Some(short) = &option.short {
                    names.push(short.clone());
                }
                if let Some(long) = &option.long {
                    names.push(long.clone());
                }
                let label = if names.is_empty() {
                    option.name.clone()
                } else {
                    format!("{} ({})", names.join(", "), option.name)
                };
                let field_type = if option.flag {
                    "(flag)".to_string()
                } else {
                    format!("<{}>", option.field_type_help)
                };
                let mut annotations = Vec::new();
                if option.required {
                    annotations.push("required");
                }
                if option.repeatable {
                    annotations.push("repeatable");
                }
                let nargs_annotation;
                if let Some(nargs) = option.nargs {
                    nargs_annotation = format!("nargs={nargs}");
                    annotations.push(&nargs_annotation);
                }
                if option.value_source {
                    annotations.push("value-source");
                }
                let annotations = if annotations.is_empty() {
                    String::new()
                } else {
                    format!(" [{}]", annotations.join(", "))
                };
                help.push_str(&format!(
                    "  {:<28} {:<16} {}{}\n",
                    label, field_type, option.help, annotations
                ));
            }
            help.push('\n');
        }

        if let Some(where_help) = render_where_help(command_path) {
            help.push_str(&where_help);
            help.push('\n');
        }

        if let Some(pagination_help) = render_pagination_help(command) {
            help.push_str(&pagination_help);
            help.push('\n');
        }

        help.push_str(&render_pipe_help());
        help.push('\n');

        if let Some(examples) = &command.examples {
            help.push_str(&paint(ThemeRole::Title, "Examples:"));
            help.push('\n');
            for line in examples.lines() {
                let command = command_path.join(" ");
                let example = if line.is_empty() {
                    format!("  {command}")
                } else {
                    format!("  {command} {line}")
                };
                help.push_str(&paint_command(example));
                help.push('\n');
            }
        }

        Ok(help.trim_end().to_string())
    }

    pub fn render_pipe_topic_help(&self, topic: Option<&str>) -> Result<String, AppError> {
        render_pipe_topic_help(topic)
    }

    pub fn render_shell_topic_help(&self, topic: Option<&str>) -> Result<String, AppError> {
        render_shell_topic_help(topic)
    }

    pub fn render_jsonpath_help(&self) -> String {
        let title = paint(ThemeRole::Title, "JSONPath");
        let body = colorize_help_commands(
            r#"Use object show --path to select part of an object's data.
JSONPath starts with '$', the root of the data, not the whole object.

Syntax:
  $        All data
  .field   An object member; chain members with dots
  [0]      The first array element (indexes start at zero)
  [*]      Every array element

Examples:
  object show --class Hosts --name host-1 --path '$.facts' - All facts
  object show --class Hosts --name host-1 --path '$.facts.operating_system' - Operating system fields
  object show --class Hosts --name host-1 --path '$.facts.network.interfaces[0].name' - First interface name
  object show --class Hosts --name host-1 --path '$.facts.network.interfaces[*].name' - Every interface name

Quoting:
  Quote the expression in your shell to protect '$' and '*'.
  Prefer --path '$.facts'. If the root is missing, the CLI tries adding '$' or '$.'.
  For example, '.facts' and 'facts' become '$.facts', with a warning.
  Correction is only applied if the resulting expression is valid JSONPath.

Output:
  --path implies --data and keeps sorted, flattened key/value rows with full paths.
  Selected objects and arrays use the same display as ordinary --data output.
  Different values sharing a flattened key keep separate rows.
  Selected values with no flattened fields are displayed as-is.
  --path only filters the text data display.
  --json (or --output json) returns the full object as JSON.
  A valid path with no matches produces a warning.

Related help:
  help object show
  help pipe selectors - Selectors for pipeline stages"#,
        );
        format!("{title}\n\n{body}")
    }
}

fn command_not_found_message(part: &str, scope: &ScopeSpec) -> String {
    let candidates = scope
        .scopes
        .keys()
        .chain(scope.commands.keys())
        .cloned()
        .collect::<Vec<_>>();
    match did_you_mean_message(part, candidates) {
        Some(hint) => format!("{part}. {hint}"),
        None => part.to_string(),
    }
}

fn scope_command_summary(scope: &ScopeSpec) -> String {
    scope
        .scopes
        .keys()
        .chain(scope.commands.keys())
        .cloned()
        .collect::<Vec<_>>()
        .join(", ")
}

fn render_scope_summary(scope_name: &str, summary: &str, name_width: usize) -> Vec<String> {
    let terminal_width = terminal_width().unwrap_or(120);
    render_scope_summary_at_width(scope_name, summary, name_width, terminal_width)
}

fn render_scope_summary_at_width(
    scope_name: &str,
    summary: &str,
    name_width: usize,
    terminal_width: usize,
) -> Vec<String> {
    let inline_width = 2 + name_width + 1 + summary.len();

    if inline_width <= terminal_width {
        return vec![format!("  {scope_name:<name_width$} {summary}")];
    }

    let summary_width = terminal_width.saturating_sub(2 + name_width + 1).max(24);
    let mut wrapped = wrap_comma_list(summary, summary_width).into_iter();
    let mut lines = Vec::new();
    if let Some(first) = wrapped.next() {
        lines.push(format!("  {scope_name:<name_width$} {first}"));
    }
    lines.extend(wrapped.map(|line| format!("  {:<name_width$} {line}", "")));
    lines
}

fn wrap_comma_list(text: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();

    for item in text.split(", ") {
        let candidate = if current.is_empty() {
            item.to_string()
        } else {
            format!("{current}, {item}")
        };
        if !current.is_empty() && candidate.len() > width {
            lines.push(current);
            current = item.to_string();
        } else {
            current = candidate;
        }
    }

    if !current.is_empty() {
        lines.push(current);
    }

    lines
}

fn render_pipe_help() -> String {
    render_pipe_help_lines().join("\n") + "\n"
}

fn render_pipe_help_lines() -> Vec<String> {
    vec![
        paint(ThemeRole::Title, "Pipe:"),
        format!(
            "  Use {} for output pipeline syntax, filters, projections, sorting, and examples.",
            paint_command("help pipe")
        ),
    ]
}

fn render_shell_help_lines() -> Vec<String> {
    vec![
        paint(ThemeRole::Title, "Shell:"),
        format!(
            "  Use {} for REPL navigation, pagination, and exit commands.",
            paint_command("help shell")
        ),
    ]
}

fn render_pipe_topic_help(topic: Option<&str>) -> Result<String, AppError> {
    let mut lines = Vec::new();
    macro_rules! line {
        ($value:expr) => {
            lines.push($value.to_string());
        };
    }

    if let Some(topic) = topic {
        let Some(help) = topic_help(topic) else {
            return Err(AppError::CommandNotFound(format!("pipe {topic}")));
        };
        line!(paint(ThemeRole::Title, format!("Pipe: {topic}")));
        line!(colorize_help_commands(help));
        return Ok(lines.join("\n"));
    }

    line!(paint(ThemeRole::Title, "Pipe"));
    line!("Append pipe stages after a command to transform semantic output before table, JSON, JSONL, CSV, TSV, or text rendering.");
    line!("");
    line!(paint(ThemeRole::Title, "Topics:"));
    for topic in help_topics() {
        line!(format!(
            "  {} {}",
            paint_command(format!("help pipe {:<10}", topic.name())),
            topic.summary()
        ));
    }
    line!("");
    line!(paint(ThemeRole::Title, "Verbs:"));
    for summary in verb_summaries() {
        line!(format!(
            "  {:<14} {:<9} {}",
            summary.names(),
            summary.topic(),
            summary.summary()
        ));
    }
    line!("");
    line!("Examples:");
    line!(paint_command(
        "  object list --class Hosts | grep os_version"
    ));
    line!(paint_command("  object list --class Hosts | V 129.240"));
    line!(paint_command(
        "  object list --class Hosts | F os_version 26"
    ));
    line!(paint_command(
        "  object list --class Hosts | P Name os_version | S os_version | L 10"
    ));
    line!(paint_command(
        "  object list --class Hosts | G os_version AS \"OS Version\" | A count AS Hosts"
    ));

    Ok(lines.join("\n"))
}

fn render_shell_topic_help(topic: Option<&str>) -> Result<String, AppError> {
    let mut lines = Vec::new();
    macro_rules! line {
        ($value:expr) => {
            lines.push($value.to_string());
        };
    }

    if let Some(topic) = topic {
        line!(paint(ThemeRole::Title, format!("Shell: {topic}")));
        match topic {
            "navigation" => {
                line!(format!(
                    "  Type a scope name to enter it, for example {} or {}.",
                    paint_command("object"),
                    paint_command("collection")
                ));
                line!("  Type a nested scope name to descend further.");
                line!(format!(
                    "  Use {} to leave the current scope.",
                    paint_command("..")
                ));
                line!(format!(
                    "  Use {} to leave the current scope, or {} at root to leave the REPL.",
                    paint_command("exit"),
                    paint_command("exit")
                ));
                line!("  Use Ctrl-D to leave the REPL.");
            }
            "pagination" => {
                line!(format!(
                    "  After a paginated list result, type {} to fetch the next page.",
                    paint_command("next")
                ));
                line!("  If repl.enter_fetches_next_page is enabled, pressing Enter fetches the next page.");
                line!("  Esc or Ctrl-C clears pending pagination state.");
            }
            "completion" => {
                line!("  Press Tab to open or advance completions.");
                line!("  Press Shift-Tab to move backward in the completion menu.");
                line!(format!(
                    "  Option values complete after either {} or {}.",
                    paint_command("--option <value>"),
                    paint_command("--option=<value>")
                ));
                line!("  Pipe stages and supported field names complete after |.");
                line!(format!(
                    "  API-backed completions can be disabled with {}.",
                    paint_command("--completion-api-disable true")
                ));
            }
            "redirects" => {
                line!(format!(
                    "  Append {} to write rendered output, or {} to append.",
                    paint_command("> <file>"),
                    paint_command(">> <file>")
                ));
                line!(format!(
                    "  Use {} to write one file per semantic row or value.",
                    paint_command("> each:<template>")
                ));
                line!(
                    "  each: templates accept field placeholders such as {Name}, {value}, and {n}."
                );
                line!("  Redirect operators must be standalone, whitespace-delimited tokens.");
                line!("  Parent directories must already exist.");
                line!("  File redirects honor output.color; auto and never strip ANSI styling.");
                line!(format!(
                    "  In a POSIX one-shot command, escape operators, for example {}.",
                    paint_command("hubuum-cli help \\> help.txt")
                ));
                line!("  Redirect paths complete like normal file path arguments.");
            }
            _ => return Err(AppError::CommandNotFound(format!("shell {topic}"))),
        }
        return Ok(lines.join("\n"));
    }

    line!(paint(ThemeRole::Title, "Shell"));
    line!("The REPL shell keeps a current scope, command history, and next-page state.");
    line!("");
    line!(paint(ThemeRole::Title, "Help:"));
    line!(paint_command("  help"));
    line!(paint_command("  help <scope>"));
    line!(paint_command("  help <command>"));
    line!(paint_command("  ? <command>"));
    line!(paint_command("  help pipe"));
    line!(paint_command("  help pipe <topic>"));
    line!(paint_command("  help shell"));
    line!(paint_command("  help shell <topic>"));
    line!(paint_command("  help jsonpath"));
    line!("");
    line!(paint(ThemeRole::Title, "Topics:"));
    line!(format!(
        "  {} Type a scope name to enter it.",
        paint_command("help shell navigation")
    ));
    line!(format!(
        "  {} Type next to fetch the next page.",
        paint_command("help shell pagination")
    ));
    line!(format!("  {}", paint_command("help shell completion")));
    line!(format!("  {}", paint_command("help shell redirects")));
    line!("");
    line!("Pipes:");
    line!(format!(
        "  Append {} stages after commands to filter or reshape output before rendering.",
        paint_command("|")
    ));
    line!(format!(
        "  Use {} for pipeline syntax and examples.",
        paint_command("help pipe")
    ));

    Ok(lines.join("\n"))
}

fn colorize_help_commands(text: &str) -> String {
    text.lines()
        .map(|line| {
            let trimmed = line.trim_start();
            if let Some((command, description)) = command_help_fragment(trimmed) {
                let indent_len = line.len() - trimmed.len();
                if let Some(description) = description {
                    format!(
                        "{}{} - {}",
                        &line[..indent_len],
                        paint_command(command),
                        description
                    )
                } else {
                    format!("{}{}", &line[..indent_len], paint_command(command))
                }
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn command_help_fragment(trimmed: &str) -> Option<(&str, Option<&str>)> {
    if !is_command_help_line(trimmed) {
        return None;
    }

    match trimmed.split_once(" - ") {
        Some((command, description)) => Some((command, Some(description))),
        None => Some((trimmed, None)),
    }
}

const PIPE_TOPIC_COMMAND_PREFIXES: &[&str] = &["|", ">>", ">", "object ", "help ", "? "];

fn is_command_help_line(trimmed: &str) -> bool {
    PIPE_TOPIC_COMMAND_PREFIXES
        .iter()
        .any(|prefix| trimmed.starts_with(prefix))
}

fn render_where_help(command_path: &[String]) -> Option<String> {
    let specs = filter_specs_for_command_path(command_path)?;
    let fields = specs
        .iter()
        .map(|spec| {
            if spec.is_json_root() {
                format!("{}.<path>", spec.public_name())
            } else {
                spec.public_name().to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(", ");

    let mut operator_profiles = specs
        .iter()
        .map(|spec| spec.operator_profile())
        .collect::<Vec<_>>();
    operator_profiles.sort_by_key(operator_profile_rank);
    operator_profiles.dedup();

    let operators = operator_profiles
        .into_iter()
        .flat_map(completion_operators)
        .copied()
        .collect::<Vec<_>>();

    let mut help = String::new();
    help.push_str(&paint(ThemeRole::Title, "Where:"));
    help.push('\n');
    help.push_str(&format!(
        "  Syntax: {}",
        paint_command("--where 'field operator value'")
    ));
    help.push('\n');
    help.push_str(&format!(
        "  Repeat {} to combine filters with AND.\n",
        paint_command("--where")
    ));
    help.push_str("  Fields: ");
    help.push_str(&fields);
    help.push('\n');
    help.push_str("  Operators: ");
    help.push_str(&operators.join(", "));
    help.push('\n');
    if operators
        .iter()
        .any(|operator| operator.starts_with("not_"))
    {
        help.push_str(
            "  Negation: prefix an operator with not_, such as not_equals or not_icontains.\n",
        );
    }

    if specs.iter().any(|spec| spec.is_json_root()) {
        help.push_str(&format!(
            "  JSON paths: use dotted paths, for example {}.\n",
            paint_command("json_data.contact equals Entry")
        ));
    }

    Some(help)
}

fn operator_profile_rank(profile: &FilterOperatorProfile) -> u8 {
    match profile {
        FilterOperatorProfile::EqualsOnly => 0,
        FilterOperatorProfile::EqualityOnly => 1,
        FilterOperatorProfile::Boolean => 2,
        FilterOperatorProfile::String => 3,
        FilterOperatorProfile::NumericOrDate => 4,
        FilterOperatorProfile::Any => 5,
    }
}

fn render_pagination_help(command: &CommandSpec) -> Option<String> {
    let option_names = command
        .options
        .iter()
        .map(|option| option.name.as_str())
        .collect::<Vec<_>>();

    if !option_names.contains(&"limit") && !option_names.contains(&"cursor") {
        return None;
    }

    let mut help = String::new();
    help.push_str(&paint(ThemeRole::Title, "Pagination:"));
    help.push('\n');
    if option_names.contains(&"limit") {
        help.push_str(&format!(
            "  Use {} to request a page size (server maximum: 250); larger values are truncated with a warning.",
            paint_command("--limit <n>")
        ));
        help.push('\n');
    }
    if option_names.contains(&"all") {
        help.push_str(&format!(
            "  Use {} to fetch and buffer every remaining page before output pipelines run.",
            paint_command("--all")
        ));
        help.push('\n');
    }
    if option_names.contains(&"cursor") {
        help.push_str(&format!(
            "  Use {} to continue from a previous page.",
            paint_command("--cursor <token>")
        ));
        help.push('\n');
        help.push_str(&format!(
            "  In the REPL, type {} after a result with a next-page cursor to reuse it.\n",
            paint_command("next")
        ));
        help.push_str(&paint(
            ThemeRole::Muted,
            "  Esc or Ctrl-C clears the pending pagination state.\n",
        ));
        help.push_str(&paint(
            ThemeRole::Muted,
            "  If repl.enter_fetches_next_page is enabled, pressing Enter fetches the next page.\n",
        ));
    }
    Some(help)
}

impl OptionSpec {
    pub fn to_cli_option(&self) -> CliOption {
        CliOption {
            name: self.name.clone(),
            short: self.short.clone(),
            long: self.long.clone(),
            flag: self.flag,
            greedy: self.greedy,
            nargs: self.nargs,
            repeatable: self.repeatable,
            value_source: self.value_source,
            help: self.help.clone(),
            field_type: self.field_type,
            field_type_help: self.field_type_help.clone(),
            required: self.required,
            autocomplete: match self.completion {
                CompletionSpec::None => None,
                CompletionSpec::Dynamic(function) => Some(function),
                CompletionSpec::Static(_) => None,
            },
        }
    }
}

fn render_tree_scope(scope: &ScopeSpec, prefix: &str, lines: &mut Vec<String>) {
    for command in scope.commands.keys() {
        lines.push(format!("{prefix}{command}"));
    }

    for (name, nested) in &scope.scopes {
        lines.push(format!("{prefix}{name}"));
        render_tree_scope(nested, &format!("{prefix}{name} "), lines);
    }
}

pub struct ResolvedCommand<'a> {
    pub scope_path: Vec<String>,
    pub command_path: Vec<String>,
    pub command_index: usize,
    pub command: &'a CommandSpec,
}

#[cfg(test)]
mod tests {
    use super::{
        command_help_fragment, render_scope_summary_at_width, scope_command_summary,
        AsyncCommandHandler, CommandCatalogBuilder, CommandContext, CommandEffects,
        CommandInvocation, CommandOutcome, CommandSpec, CompletionSpec, OptionSpec, ScopeAction,
        ScopeSpec, WorkflowCardinality, WorkflowValueType,
    };
    use async_trait::async_trait;
    use regex::Regex;
    use serial_test::serial;
    use std::any::TypeId;
    use std::sync::Arc;

    use crate::commands::build_command_catalog;
    use crate::config::{get_config, init_config};
    use crate::errors::{AppError, ReauthenticationRetry};
    use crate::models::OutputColor;
    use crate::theme::paint_command;

    struct NoopHandler;

    #[async_trait]
    impl AsyncCommandHandler for NoopHandler {
        async fn execute(
            &self,
            _ctx: CommandContext,
            _invocation: CommandInvocation,
        ) -> Result<CommandOutcome, AppError> {
            Ok(CommandOutcome {
                output: Default::default(),
                scope_action: ScopeAction::None,
                ..Default::default()
            })
        }
    }

    fn command(name: &str) -> CommandSpec {
        let mut command = CommandSpec::new(
            name,
            Vec::new(),
            ReauthenticationRetry::Unsafe,
            CommandEffects::Mutating,
            Arc::new(NoopHandler),
        );
        command.about = Some("about".to_string());
        command
    }

    fn strip_ansi(text: &str) -> String {
        Regex::new(r"\x1b\[[0-9;]*m")
            .expect("ANSI regex should compile")
            .replace_all(text, "")
            .into_owned()
    }

    #[test]
    fn resolves_scope_and_command_from_nested_tree() {
        let mut builder = CommandCatalogBuilder::new();
        builder.add_command(&["class"], command("list"));
        let catalog = builder.build();

        let resolved = catalog
            .resolve_command(&[], &["class".to_string(), "list".to_string()])
            .expect("command should resolve");
        assert_eq!(
            resolved.command_path,
            vec!["class".to_string(), "list".to_string()]
        );
        assert_eq!(resolved.command_index, 1);

        let scoped = catalog
            .resolve_command(&["class".to_string()], &["list".to_string()])
            .expect("scoped command should resolve");
        assert_eq!(scoped.command_path, resolved.command_path);
        assert_eq!(scoped.command_index, 0);
        assert!(catalog.resolve_scope(&[], &["class".to_string()]).is_some());
    }

    #[test]
    fn workflow_effects_are_independent_from_reauthentication_retry() {
        let retryable_mutation = CommandSpec::new(
            "mutate",
            Vec::new(),
            ReauthenticationRetry::Safe,
            CommandEffects::Mutating,
            Arc::new(NoopHandler),
        );
        let conservative_read = CommandSpec::new(
            "read",
            Vec::new(),
            ReauthenticationRetry::Unsafe,
            CommandEffects::ReadOnly,
            Arc::new(NoopHandler),
        );

        assert!(retryable_mutation
            .workflow_contract()
            .effects()
            .may_mutate());
        assert!(!conservative_read.workflow_contract().effects().may_mutate());

        let catalog = build_command_catalog();
        let backup_download = catalog
            .resolve_command(&[], &["backup".to_string(), "download".to_string()])
            .expect("backup download command");
        assert_eq!(
            backup_download.command.reauthentication_retry,
            ReauthenticationRetry::Safe
        );
        assert!(backup_download
            .command
            .workflow_contract()
            .effects()
            .may_mutate());

        let alias_list = catalog
            .resolve_command(&[], &["alias".to_string(), "list".to_string()])
            .expect("alias list command");
        assert_eq!(
            alias_list.command.reauthentication_retry,
            ReauthenticationRetry::Unsafe
        );
        assert!(!alias_list
            .command
            .workflow_contract()
            .effects()
            .may_mutate());
    }

    #[test]
    fn workflow_contract_exposes_stable_command_and_input_ids() {
        let catalog = build_command_catalog();
        let resolved = catalog
            .resolve_command(&[], &["object".to_string(), "list".to_string()])
            .expect("object list command");
        let contract = resolved.command.workflow_contract();

        assert_eq!(contract.command_id(), "object list");
        assert_eq!(
            contract.input("class").map(|input| input.value_type()),
            Some(WorkflowValueType::Text)
        );
        assert_eq!(
            contract.input("where").map(|input| input.cardinality()),
            Some(WorkflowCardinality::RepeatedFixed(3))
        );
        assert_eq!(
            contract.input("all").map(|input| input.value_type()),
            Some(WorkflowValueType::Boolean)
        );
    }

    #[test]
    fn class_fields_is_canonical_and_object_fields_remains_compatible() {
        let catalog = build_command_catalog();
        let class_fields = catalog
            .resolve_command(&[], &["class".to_string(), "fields".to_string()])
            .expect("class fields command");
        let object_fields = catalog
            .resolve_command(&[], &["object".to_string(), "fields".to_string()])
            .expect("object fields compatibility command");

        assert_eq!(
            class_fields.command.workflow_contract().command_id(),
            "class fields"
        );
        assert!(class_fields
            .command
            .workflow_contract()
            .input("name")
            .is_some());
        assert_eq!(
            object_fields.command.workflow_contract().command_id(),
            "object fields"
        );
        assert!(object_fields
            .command
            .workflow_contract()
            .input("class")
            .is_some());
        assert!(object_fields
            .command
            .about
            .as_deref()
            .is_some_and(|about| about.ends_with("(deprecated)")));
        assert!(object_fields
            .command
            .long_about
            .as_deref()
            .is_some_and(|about| about.contains("use 'class fields' instead")));
    }

    #[test]
    fn render_command_help_includes_option_metadata() {
        let mut builder = CommandCatalogBuilder::new();
        let mut spec = command("list");
        spec.options.push(OptionSpec {
            name: "name".to_string(),
            short: Some("-n".to_string()),
            long: Some("--name".to_string()),
            help: "Name filter".to_string(),
            field_type_help: "string".to_string(),
            field_type: TypeId::of::<String>(),
            required: true,
            flag: false,
            greedy: false,
            nargs: None,
            repeatable: false,
            value_source: false,
            completion: CompletionSpec::None,
        });
        spec.options.push(OptionSpec {
            name: "where".to_string(),
            short: None,
            long: Some("--where".to_string()),
            help: "Filter clause".to_string(),
            field_type_help: "string".to_string(),
            field_type: TypeId::of::<String>(),
            required: false,
            flag: false,
            greedy: false,
            nargs: Some(3),
            repeatable: true,
            value_source: false,
            completion: CompletionSpec::None,
        });
        builder.add_command(&["class"], spec);
        let catalog = builder.build();

        let help = catalog
            .render_command_help(&["class".to_string(), "list".to_string()])
            .expect("help should render");
        assert!(help.contains("--name"));
        assert!(help.contains("[required]"));
        assert!(help.contains("Name filter"));
        assert!(help.contains("--where"));
        assert!(help.contains("[repeatable, nargs=3]"));
    }

    #[test]
    #[serial]
    fn render_command_help_colors_example_commands_when_enabled() {
        let previous = get_config();
        let mut config = (*previous).clone();
        config.output.color = OutputColor::Always;
        init_config(config).expect("config update");

        let mut builder = CommandCatalogBuilder::new();
        let mut spec = command("list");
        spec.examples = Some("--class Hosts".to_string());
        builder.add_command(&["object"], spec);
        let catalog = builder.build();

        let help = catalog
            .render_command_help(&["object".to_string(), "list".to_string()])
            .expect("help should render");

        init_config(previous).expect("config restore");
        assert!(help.contains("\u{1b}["));
        assert!(help.contains("object list --class Hosts"));
    }

    #[test]
    #[serial]
    fn render_command_help_omits_command_color_when_disabled() {
        let previous = get_config();
        let mut config = (*previous).clone();
        config.output.color = OutputColor::Never;
        init_config(config).expect("config update");

        let mut builder = CommandCatalogBuilder::new();
        let mut spec = command("list");
        spec.examples = Some("--class Hosts".to_string());
        builder.add_command(&["object"], spec);
        let catalog = builder.build();

        let help = catalog
            .render_command_help(&["object".to_string(), "list".to_string()])
            .expect("help should render");

        init_config(previous).expect("config restore");
        assert!(!help.contains("\u{1b}["));
        assert!(help.contains("object list --class Hosts"));
    }

    #[test]
    fn option_spec_round_trips_nargs_to_cli_option() {
        let option = OptionSpec {
            name: "where_clauses".to_string(),
            short: None,
            long: Some("--where".to_string()),
            help: "Filter clause".to_string(),
            field_type_help: "string".to_string(),
            field_type: TypeId::of::<Vec<String>>(),
            required: false,
            flag: false,
            greedy: false,
            nargs: Some(3),
            repeatable: true,
            value_source: false,
            completion: CompletionSpec::None,
        };

        assert_eq!(option.to_cli_option().nargs, Some(3));
    }

    #[test]
    fn root_scope_help_lists_scope_subcommands() {
        let catalog = build_command_catalog();
        let help = catalog.render_scope_help(&[]);
        let plain = strip_ansi(&help)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let collection_scope = catalog
            .resolve_scope(&[], &["collection".to_string()])
            .expect("collection scope");

        assert!(plain.contains("class"));
        assert!(plain.contains("object"));
        // Wrapped summaries omit the comma at a line break.
        assert_eq!(
            plain
                .replace(',', "")
                .matches("create delete fields list modify show")
                .count(),
            1
        );
        assert!(plain
            .replace(',', "")
            .contains("create delete fields hydrate list modify show"));
        assert!(plain.contains("query-usage"));
        assert!(plain.contains("event"));
        assert!(plain.contains("delivery, sink, subscription"));
        assert!(!plain.contains("event-subscription"));
        let event_help = strip_ansi(&catalog.render_scope_help(&["event".to_string()]));
        assert!(event_help.contains("delivery"));
        assert!(event_help.contains("sink"));
        assert!(event_help.contains("subscription"));
        assert!(plain.contains("collection"));
        assert!(plain.contains("principal-permissions"));
        assert_eq!(
            scope_command_summary(collection_scope),
            "permissions, create, delete, list, modify, principal-permissions, show"
        );
        assert!(plain.contains("relation"));
        assert!(plain.contains("class, object"));
        assert!(plain.contains("Pipe:"));
        assert!(plain.contains("Use help pipe"));
        assert!(!plain.contains("Examples: object list --class Hosts"));
        assert!(plain.contains("Shell:"));
        assert!(plain.contains("Use help shell"));
        assert!(!plain.contains("repl.enter_fetches_next_page"));
    }

    #[test]
    fn event_commands_are_grouped_under_one_root_scope() {
        let catalog = build_command_catalog();

        for path in [
            ["event", "sink", "list"],
            ["event", "subscription", "list"],
            ["event", "delivery", "list"],
        ] {
            let path = path.map(str::to_string);
            assert!(catalog.resolve_command(&[], &path).is_ok(), "{path:?}");
        }
        for old_path in [
            ["event-sink", "list"],
            ["event-subscription", "list"],
            ["event-delivery", "list"],
        ] {
            let path = old_path.map(str::to_string);
            assert!(catalog.resolve_command(&[], &path).is_err(), "{path:?}");
        }
    }

    #[test]
    #[serial]
    fn scope_help_colors_only_command_fragment_in_prose() {
        let previous = get_config();
        let mut config = (*previous).clone();
        config.output.color = OutputColor::Always;
        init_config(config).expect("config update");

        let catalog = build_command_catalog();
        let help = catalog.render_scope_help(&[]);
        let line = help
            .lines()
            .find(|line| strip_ansi(line).contains("Use help pipe"))
            .expect("pipe help line should render");
        let expected = format!("Use {}", paint_command("help pipe"));

        init_config(previous).expect("config restore");
        assert!(line.contains(&expected));
        assert!(!line.trim_start().starts_with("\u{1b}["));
    }

    #[test]
    fn pipe_topic_colorization_splits_command_fragments_from_descriptions() {
        assert_eq!(
            command_help_fragment("| F <field> <regex> - keep matching rows"),
            Some(("| F <field> <regex>", Some("keep matching rows")))
        );
        assert_eq!(
            command_help_fragment("object list --class Hosts | C"),
            Some(("object list --class Hosts | C", None))
        );
        assert_eq!(command_help_fragment("Examples:"), None);
    }

    #[test]
    fn audit_help_exposes_working_commands_and_hides_unsupported_filters() {
        let catalog = build_command_catalog();
        let scope_help = catalog.render_scope_help(&["audit".to_string()]);
        let list_help = catalog
            .render_command_help(&["audit".to_string(), "list".to_string()])
            .expect("audit list help should render");
        let show_help = catalog
            .render_command_help(&["audit".to_string(), "show".to_string()])
            .expect("audit show help should render");

        assert!(scope_help.contains("list"));
        assert!(scope_help.contains("show"));
        assert!(scope_help.contains("resource"));
        assert!(!list_help.contains("--entity-type"));
        assert!(!list_help.contains("--entity-id"));
        assert!(list_help.contains("user, system, or worker"));
        assert!(show_help.contains("Show a single audit event by id"));
        assert!(show_help.contains("--id"));
        assert!(show_help.contains("--complete"));
    }

    #[test]
    fn scope_summary_uses_one_line_when_terminal_is_wide_enough() {
        let lines = render_scope_summary_at_width(
            "collection",
            "permissions, create, delete, list, modify, principal-permissions, show",
            "service-account".len(),
            120,
        );

        assert_eq!(
            lines,
            vec![
                "  collection      permissions, create, delete, list, modify, principal-permissions, show"
            ]
        );
    }

    #[test]
    fn scope_summary_wraps_at_a_fixed_narrow_width() {
        let name_width = "service-account".len();
        let lines = render_scope_summary_at_width(
            "collection",
            "permissions, create, delete, list, modify, principal-permissions, show",
            name_width,
            60,
        );

        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("permissions, create, delete, list"));
        assert!(lines[1].starts_with(&" ".repeat(2 + name_width + 1)));
        assert_eq!(lines[1].trim(), "principal-permissions, show");
    }

    #[test]
    fn pipe_topic_help_explains_field_specific_filters() {
        let catalog = CommandCatalogBuilder::new().build();
        let help = catalog
            .render_pipe_topic_help(None)
            .expect("pipe index should render");
        let search = catalog
            .render_pipe_topic_help(Some("search"))
            .expect("pipe search should render");
        let group = catalog
            .render_pipe_topic_help(Some("group"))
            .expect("pipe group should render");
        let project = catalog
            .render_pipe_topic_help(Some("project"))
            .expect("pipe project should render");
        let distinct = catalog
            .render_pipe_topic_help(Some("distinct"))
            .expect("pipe distinct should render");
        let help = strip_ansi(&help);
        let search = strip_ansi(&search);
        let group = strip_ansi(&group);
        let project = strip_ansi(&project);
        let distinct = strip_ansi(&distinct);

        assert!(help.contains("help pipe search"));
        assert!(help.contains("help pipe group"));
        assert!(search.contains("F os_version 26"));
        assert!(search.contains("F data.cpu.cores>=8"));
        assert!(search.contains("K ipv4"));
        assert!(group.contains("G os_version AS"));
        assert!(group.contains("A count AS Hosts"));
        assert!(group.contains("A GLOBAL"));
        assert!(group.contains("count_distinct(os_version)"));
        assert!(group.contains("first(created_at)"));
        assert!(group.contains("last(occurred_at)"));
        assert!(project.contains("P <field> AS <name>"));
        assert!(project.contains("commas are required"));
        assert!(project.contains("no match becomes null"));
        assert!(distinct.contains("D <selector>, <selector>"));
        assert!(distinct.contains("missing differs from JSON null"));
        assert!(distinct.contains("never merges members"));
    }

    #[test]
    fn shell_topic_help_explains_repl_navigation_and_pagination() {
        let catalog = CommandCatalogBuilder::new().build();
        let help = catalog
            .render_shell_topic_help(None)
            .expect("shell index should render");
        let navigation = catalog
            .render_shell_topic_help(Some("navigation"))
            .expect("shell navigation should render");
        let pagination = catalog
            .render_shell_topic_help(Some("pagination"))
            .expect("shell pagination should render");
        let completion = catalog
            .render_shell_topic_help(Some("completion"))
            .expect("shell completion should render");
        let redirects = catalog
            .render_shell_topic_help(Some("redirects"))
            .expect("shell redirects should render");
        let help = strip_ansi(&help);
        let navigation = strip_ansi(&navigation);
        let pagination = strip_ansi(&pagination);
        let completion = strip_ansi(&completion);
        let redirects = strip_ansi(&redirects);

        assert!(help.contains("help shell navigation"));
        assert!(navigation.contains("Type a scope name"));
        assert!(pagination.contains("next to fetch the next page"));
        assert!(pagination.contains("repl.enter_fetches_next_page"));
        assert!(completion.contains("Press Tab"));
        assert!(completion.contains("--option=<value>"));
        assert!(redirects.contains("Append > <file>"));
        assert!(redirects.contains(">> <file>"));
        assert!(redirects.contains("standalone, whitespace-delimited"));
        assert!(redirects.contains("auto and never strip ANSI"));
    }

    #[test]
    fn nested_scope_help_lists_generated_children() {
        let catalog = build_command_catalog();
        let help = catalog.render_scope_help(&["relation".to_string()]);

        assert!(help.contains("class"));
        assert!(help.contains("object"));
        assert!(help.contains("create, delete, direct, graph, list, show"));
    }

    #[test]
    fn task_where_help_lists_only_equals_and_omits_negation() {
        let catalog = build_command_catalog();
        let help = catalog
            .render_command_help(&["task".to_string(), "list".to_string()])
            .expect("task help should render");
        let plain = strip_ansi(&help);
        assert!(plain.lines().any(|line| line.trim() == "Operators: equals"));
        assert!(!plain.contains("Negation:"));
        assert!(!plain.contains("not_equals"));
    }

    #[test]
    fn list_command_help_includes_where_guide() {
        let catalog = build_command_catalog();
        let help = catalog
            .render_command_help(&["object".to_string(), "list".to_string()])
            .expect("help should render");
        let plain = strip_ansi(&help);

        assert!(plain.contains("Where:"));
        assert!(plain.contains("Syntax: --where 'field operator value'"));
        assert!(plain.contains("Repeat --where to combine filters with AND."));
        assert!(plain.contains("json_data.<path>"));
        assert!(plain.contains("data.<path>"));
        assert!(plain.contains("json_data.contact equals Entry"));
        assert!(plain.contains("Pagination:"));
        assert!(plain.contains(
            "Use --limit <n> to request a page size (server maximum: 250); larger values are truncated with a warning."
        ));
        assert!(plain.contains("Use --cursor <token> to continue from a previous page."));
        assert!(plain.contains(
            "Use --all to fetch and buffer every remaining page before output pipelines run."
        ));
        assert!(plain.contains("type next"));
        assert!(plain.contains("repl.enter_fetches_next_page"));
        assert!(plain.contains("Pipe:"));
        assert!(plain.contains("Use help pipe"));
        assert!(!plain.contains("VALUE/VAL <path>"));
    }

    #[test]
    fn all_registered_commands_have_about_text() {
        let catalog = build_command_catalog();
        let mut missing = Vec::new();
        collect_commands_missing_about(&catalog.root, &mut Vec::new(), &mut missing);

        assert!(
            missing.is_empty(),
            "commands missing about text: {}",
            missing.join(", ")
        );
    }

    #[test]
    fn list_commands_expose_generic_filter_and_paging_options() {
        let catalog = build_command_catalog();

        for path in [
            vec!["class", "list"],
            vec!["group", "list"],
            vec!["collection", "list"],
            vec!["object", "list"],
            vec!["user", "list"],
            vec!["export", "list"],
            vec!["relation", "class", "list"],
            vec!["relation", "class", "direct"],
            vec!["relation", "object", "list"],
            vec!["relation", "object", "direct"],
        ] {
            let resolved = catalog
                .resolve_command(
                    &[],
                    &path
                        .into_iter()
                        .map(|part| part.to_string())
                        .collect::<Vec<_>>(),
                )
                .expect("list command should resolve");
            let option_names = resolved
                .command
                .options
                .iter()
                .map(|option| option.name.as_str())
                .collect::<Vec<_>>();
            assert!(option_names.contains(&"where_clauses"));
            assert!(option_names.contains(&"sort_clauses"));
            assert!(option_names.contains(&"limit"));
            assert!(option_names.contains(&"cursor"));
            assert!(option_names.contains(&"include_total"));
        }

        for path in [["task", "events"], ["import", "results"]] {
            let resolved = catalog
                .resolve_command(
                    &[],
                    &path.iter().map(|part| part.to_string()).collect::<Vec<_>>(),
                )
                .expect("cursor command should resolve");
            let option_names = resolved
                .command
                .options
                .iter()
                .map(|option| option.name.as_str())
                .collect::<Vec<_>>();
            assert!(!option_names.contains(&"where_clauses"));
            assert!(option_names.contains(&"sort_clauses"));
            assert!(option_names.contains(&"limit"));
            assert!(option_names.contains(&"cursor"));
            assert!(option_names.contains(&"include_total"));
            assert!(option_names.contains(&"all"));
        }
    }

    #[test]
    fn every_cursor_paginated_command_exposes_all() {
        let catalog = build_command_catalog();
        let mut checked = 0;
        let mut missing = Vec::new();
        collect_cursor_commands_without_all(
            &catalog.root,
            &mut Vec::new(),
            &mut checked,
            &mut missing,
        );
        assert!(checked > 0, "expected to find cursor-paginated commands");
        assert!(
            missing.is_empty(),
            "cursor-paginated commands missing --all: {}",
            missing.join(", ")
        );
    }

    #[test]
    fn client_capability_commands_are_registered() {
        let catalog = build_command_catalog();

        for path in [
            &["auth", "providers"][..],
            &["admin", "config"][..],
            &["backup", "create"][..],
            &["restore", "stage"][..],
            &["computed", "shared", "list"][..],
            &["computed", "personal", "list"][..],
            &["object", "aggregate"][..],
        ] {
            assert!(catalog
                .resolve_command(
                    &[],
                    &path.iter().map(|part| part.to_string()).collect::<Vec<_>>(),
                )
                .is_ok());
        }
    }

    #[test]
    fn command_catalog_only_exposes_allowed_id_options() {
        let catalog = build_command_catalog();
        let mut exposed = Vec::new();
        collect_exposed_id_options(&catalog.root, &mut Vec::new(), &mut exposed);

        let allowed = [
            "audit show --id",
            "auth approval show --id",
            "backup download --task",
            "backup show --task",
            "bg forget --id",
            "bg output --id",
            "bg show --id",
            "bg watch --task",
            "class query-usage delete --id",
            "class query-usage replace --id",
            "class schema cancel --task",
            "class schema generate-report --task",
            "class schema report --task",
            "class schema suggestion --task",
            "class schema work --task",
            "event delivery dead --id",
            "event delivery retry --id",
            "event delivery show --id",
            // External principals can share display names across identity scopes.
            // Membership mutations therefore use exact principal/group identities.
            "group member add --group-id",
            "group member add --principal-id",
            "group member remove --group-id",
            "group member remove --principal-id",
            "history class --class-id",
            "history computed --class-id",
            "history computed --object-id",
            "history object --class-id",
            "history object --object-id",
            "history object-name --class-id",
            "history objects --class-id",
            "history relations --class-id",
            "history relations --object-id",
            "history show --class-id",
            "history show --id",
            "history show --object-id",
            "history timeline class --class-id",
            "history timeline object --class-id",
            "history timeline object --object-id",
            "import results --id",
            "import show --id",
            "jobs forget --id",
            "jobs output --id",
            "jobs show --id",
            "jobs watch --task",
            "me token activity --token-id",
            "object hydrate --class-id",
            "object hydrate --object-id",
            "service-account token activity --token-id",
            "service-account token clone --token-id",
            "service-account token renew --token-id",
            "service-account token revoke --token-id",
            "service-account token show --token-id",
            "task cancel --id",
            "task events --id",
            "task output --id",
            "task show --id",
            "task wait --id",
            "user token activity --token-id",
            "user token clone --token-id",
            "user token renew --token-id",
            "user token revoke --token-id",
            "user token show --token-id",
        ];

        exposed.sort();
        assert_eq!(exposed, allowed);
    }

    #[test]
    fn audit_show_id_has_dynamic_completion() {
        let catalog = build_command_catalog();
        let audit_show = catalog
            .resolve_command(&[], &["audit".to_string(), "show".to_string()])
            .expect("audit show should resolve");
        let id = audit_show
            .command
            .options
            .iter()
            .find(|option| option.long.as_deref() == Some("--id"))
            .expect("audit show should expose --id");

        assert!(matches!(id.completion, CompletionSpec::Dynamic(_)));
    }

    #[test]
    fn active_token_id_options_have_dynamic_completion() {
        let catalog = build_command_catalog();

        for path in [
            ["user", "token", "activity"],
            ["user", "token", "show"],
            ["user", "token", "clone"],
            ["user", "token", "revoke"],
            ["service-account", "token", "activity"],
            ["service-account", "token", "show"],
            ["service-account", "token", "clone"],
            ["service-account", "token", "revoke"],
        ] {
            let command_path = path.map(str::to_string);
            let resolved = catalog
                .resolve_command(&[], &command_path)
                .unwrap_or_else(|_| panic!("{command_path:?} should resolve"));
            let token_id = resolved
                .command
                .options
                .iter()
                .find(|option| option.long.as_deref() == Some("--token-id"))
                .unwrap_or_else(|| panic!("{command_path:?} should expose --token-id"));

            assert!(matches!(token_id.completion, CompletionSpec::Dynamic(_)));
        }
    }

    #[test]
    fn audit_actor_kind_has_dynamic_completion() {
        let catalog = build_command_catalog();
        let audit_list = catalog
            .resolve_command(&[], &["audit".to_string(), "list".to_string()])
            .expect("audit list should resolve");
        let actor_kind = audit_list
            .command
            .options
            .iter()
            .find(|option| option.long.as_deref() == Some("--actor-kind"))
            .expect("audit list should expose --actor-kind");

        assert!(matches!(actor_kind.completion, CompletionSpec::Dynamic(_)));
    }

    #[test]
    fn computed_path_options_have_dynamic_completion() {
        let catalog = build_command_catalog();

        for path in [
            ["computed", "shared", "create"],
            ["computed", "shared", "update"],
            ["computed", "shared", "preview"],
            ["computed", "personal", "create"],
            ["computed", "personal", "update"],
            ["computed", "personal", "preview"],
        ] {
            let command_path = path.map(str::to_string);
            let resolved = catalog
                .resolve_command(&[], &command_path)
                .unwrap_or_else(|_| panic!("{command_path:?} should resolve"));
            let option = resolved
                .command
                .options
                .iter()
                .find(|option| option.long.as_deref() == Some("--path"))
                .unwrap_or_else(|| panic!("{command_path:?} should expose --path"));

            assert!(matches!(option.completion, CompletionSpec::Dynamic(_)));
        }
    }

    #[test]
    fn object_computed_options_are_repeatable_and_have_dynamic_completion() {
        let catalog = build_command_catalog();

        for path in [["object", "list"], ["object", "show"]] {
            let command_path = path.map(str::to_string);
            let resolved = catalog
                .resolve_command(&[], &command_path)
                .unwrap_or_else(|_| panic!("{command_path:?} should resolve"));
            let option = resolved
                .command
                .options
                .iter()
                .find(|option| option.long.as_deref() == Some("--computed"))
                .unwrap_or_else(|| panic!("{command_path:?} should expose --computed"));

            assert!(option.repeatable);
            assert_eq!(option.nargs, Some(1));
            assert!(matches!(option.completion, CompletionSpec::Dynamic(_)));
        }
    }

    #[test]
    fn existing_entity_reference_options_have_dynamic_completion() {
        let catalog = build_command_catalog();

        for (path, option_name) in [
            (&["group", "add_user"][..], "--groupname"),
            (&["group", "add_user"][..], "--username"),
            (&["group", "remove_user"][..], "--groupname"),
            (&["group", "remove_user"][..], "--username"),
            (&["group", "add_service_account"][..], "--groupname"),
            (&["group", "add_service_account"][..], "--name"),
            (&["group", "remove_service_account"][..], "--groupname"),
            (&["group", "remove_service_account"][..], "--name"),
            (&["group", "show"][..], "--groupname"),
            (&["group", "modify"][..], "--groupname"),
            (&["user", "show"][..], "--username"),
            (&["user", "delete"][..], "--username"),
            (&["user", "modify"][..], "--username"),
            (&["user", "set-password"][..], "--username"),
            (&["user", "token", "list"][..], "--username"),
            (&["user", "token", "show"][..], "--username"),
            (&["user", "token", "create"][..], "--username"),
            (&["user", "token", "clone"][..], "--username"),
            (&["user", "token", "revoke"][..], "--username"),
            (&["service-account", "show"][..], "--name"),
            (&["service-account", "delete"][..], "--name"),
            (&["service-account", "disable"][..], "--name"),
            (&["service-account", "token", "list"][..], "--name"),
            (&["service-account", "token", "show"][..], "--name"),
            (&["service-account", "token", "create"][..], "--name"),
            (&["service-account", "token", "clone"][..], "--name"),
            (&["service-account", "token", "revoke"][..], "--name"),
            (&["remote-target", "show"][..], "--name"),
            (&["remote-target", "update"][..], "--name"),
            (&["remote-target", "delete"][..], "--name"),
            (&["remote-target", "invoke"][..], "--name"),
            (&["event", "delivery", "show"][..], "--id"),
            (&["event", "delivery", "retry"][..], "--id"),
            (&["event", "delivery", "dead"][..], "--id"),
            (&["audit", "resource"][..], "--name"),
            (&["collection", "principal-permissions"][..], "--principal"),
        ] {
            let command_path = path.iter().map(|part| part.to_string()).collect::<Vec<_>>();
            let resolved = catalog
                .resolve_command(&[], &command_path)
                .unwrap_or_else(|_| panic!("{command_path:?} should resolve"));
            let option = resolved
                .command
                .options
                .iter()
                .find(|option| option.long.as_deref() == Some(option_name))
                .unwrap_or_else(|| panic!("{command_path:?} should expose {option_name}"));

            assert!(
                matches!(option.completion, CompletionSpec::Dynamic(_)),
                "{command_path:?} {option_name} should have dynamic completion"
            );
        }
    }

    #[test]
    fn history_commands_keep_name_completion_and_allow_retained_resource_ids() {
        let catalog = build_command_catalog();
        let class_history = catalog
            .resolve_command(&[], &["history".to_string(), "class".to_string()])
            .expect("history class should resolve");
        let object_history = catalog
            .resolve_command(&[], &["history".to_string(), "object".to_string()])
            .expect("history object should resolve");
        let history_show = catalog
            .resolve_command(&[], &["history".to_string(), "show".to_string()])
            .expect("history show should resolve");

        let class_option = class_history
            .command
            .options
            .iter()
            .find(|option| option.long.as_deref() == Some("--class"))
            .expect("history class should expose --class");
        assert!(matches!(
            class_option.completion,
            CompletionSpec::Dynamic(_)
        ));
        assert!(class_history
            .command
            .options
            .iter()
            .any(|option| option.long.as_deref() == Some("--class-id")));

        let object_options = &object_history.command.options;
        let object_class = object_options
            .iter()
            .find(|option| option.long.as_deref() == Some("--class"))
            .expect("history object should expose --class");
        let object_name = object_options
            .iter()
            .find(|option| option.long.as_deref() == Some("--name"))
            .expect("history object should expose --name");
        assert!(matches!(
            object_class.completion,
            CompletionSpec::Dynamic(_)
        ));
        assert!(matches!(object_name.completion, CompletionSpec::Dynamic(_)));
        for long in ["--class-id", "--object-id"] {
            assert!(object_options
                .iter()
                .any(|option| option.long.as_deref() == Some(long)));
        }

        for long in [
            "--class",
            "--class-id",
            "--name",
            "--object-id",
            "--id",
            "--at",
        ] {
            assert!(history_show
                .command
                .options
                .iter()
                .any(|option| option.long.as_deref() == Some(long)));
        }
    }

    #[test]
    fn common_format_and_task_filters_have_dynamic_completion() {
        let catalog = build_command_catalog();
        let task_list = catalog
            .resolve_command(&[], &["task".to_string(), "list".to_string()])
            .expect("task list should resolve");

        for long in ["--output", "--kind", "--status"] {
            let option = task_list
                .command
                .options
                .iter()
                .find(|option| option.long.as_deref() == Some(long))
                .unwrap_or_else(|| panic!("{long} should be exposed"));
            assert!(matches!(option.completion, CompletionSpec::Dynamic(_)));
        }

        let remote_create = catalog
            .resolve_command(&[], &["remote-target".to_string(), "create".to_string()])
            .expect("remote-target create should resolve");
        for long in ["--method", "--subject-types", "--auth-type"] {
            let option = remote_create
                .command
                .options
                .iter()
                .find(|option| option.long.as_deref() == Some(long))
                .unwrap_or_else(|| panic!("{long} should be exposed"));
            assert!(matches!(option.completion, CompletionSpec::Dynamic(_)));
        }

        let remote_invoke = catalog
            .resolve_command(&[], &["remote-target".to_string(), "invoke".to_string()])
            .expect("remote-target invoke should resolve");
        let subject = remote_invoke
            .command
            .options
            .iter()
            .find(|option| option.long.as_deref() == Some("--subject"))
            .expect("--subject should be exposed");
        assert!(matches!(subject.completion, CompletionSpec::Dynamic(_)));

        let export_create = catalog
            .resolve_command(&[], &["export".to_string(), "create".to_string()])
            .expect("export create should resolve");
        let content_type = export_create
            .command
            .options
            .iter()
            .find(|option| option.long.as_deref() == Some("--content-type"))
            .expect("--content-type should be exposed");
        assert!(matches!(
            content_type.completion,
            CompletionSpec::Dynamic(_)
        ));
    }

    #[test]
    fn command_resolution_suggests_nearby_words() {
        let catalog = build_command_catalog();
        let err = match catalog.resolve_command(&[], &["clas".to_string(), "list".to_string()]) {
            Ok(_) => panic!("mistyped command should fail"),
            Err(err) => err,
        };

        assert!(err.to_string().contains("Did you mean 'class'?"));
    }

    fn collect_commands_missing_about(
        scope: &ScopeSpec,
        path: &mut Vec<String>,
        missing: &mut Vec<String>,
    ) {
        for command in scope.commands.values() {
            if command
                .about
                .as_deref()
                .is_none_or(|about| about.trim().is_empty())
            {
                let mut command_path = path.clone();
                command_path.push(command.name.clone());
                missing.push(command_path.join(" "));
            }
        }

        for nested_scope in scope.scopes.values() {
            path.push(nested_scope.name.clone());
            collect_commands_missing_about(nested_scope, path, missing);
            path.pop();
        }
    }

    fn collect_cursor_commands_without_all(
        scope: &ScopeSpec,
        path: &mut Vec<String>,
        checked: &mut usize,
        missing: &mut Vec<String>,
    ) {
        for command in scope.commands.values() {
            let has_cursor = command.options.iter().any(|option| {
                option
                    .long
                    .as_deref()
                    .is_some_and(|long| long == "--cursor" || long.starts_with("--cursor-"))
            });
            let has_all = command
                .options
                .iter()
                .any(|option| option.long.as_deref() == Some("--all"));
            if has_cursor {
                *checked += 1;
                if !has_all {
                    let mut command_path = path.clone();
                    command_path.push(command.name.clone());
                    missing.push(command_path.join(" "));
                }
            }
        }

        for nested_scope in scope.scopes.values() {
            path.push(nested_scope.name.clone());
            collect_cursor_commands_without_all(nested_scope, path, checked, missing);
            path.pop();
        }
    }

    fn collect_exposed_id_options(
        scope: &ScopeSpec,
        path: &mut Vec<String>,
        exposed: &mut Vec<String>,
    ) {
        for command in scope.commands.values() {
            let mut command_path = path.clone();
            command_path.push(command.name.clone());
            for option in &command.options {
                let long = option.long.as_deref().unwrap_or_default();
                if matches!(
                    long,
                    "--id"
                        | "--token-id"
                        | "--task"
                        | "--class-id"
                        | "--object-id"
                        | "--collection-id"
                        | "--owner-group-id"
                        | "--group-id"
                        | "--sink-id"
                        | "--relation-id"
                        | "--principal-id"
                ) {
                    exposed.push(format!("{} {long}", command_path.join(" ")));
                }
            }
        }

        for nested_scope in scope.scopes.values() {
            path.push(nested_scope.name.clone());
            collect_exposed_id_options(nested_scope, path, exposed);
            path.pop();
        }
    }
}
