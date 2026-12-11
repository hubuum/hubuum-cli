use cli_command_derive::CommandArgs;
use serde::{Deserialize, Serialize};

use super::builder::{catalog_command, CommandDocs};
use super::{
    normalize_server_page_size, render_json_record, render_list_page, required_option,
    required_option_or_pos, CliCommand, PageSelection,
};
use crate::autocomplete::{
    actor_kinds, audit_event_ids, audit_resource_names, audit_resources, classes, collections,
    event_actions,
};
use crate::catalog::{CommandCatalogBuilder, CommandEffects};
use crate::domain::AuditEventId;
use crate::errors::{AppError, ReauthenticationRetry};
use crate::services::{AppServices, AuditActorKind, AuditListInput, AuditResourceKind, AuditScope};
use crate::tokenizer::CommandTokenizer;

pub(crate) fn register_commands(builder: &mut CommandCatalogBuilder) {
    builder
        .add_command(
            &["audit"],
            catalog_command(
                "list",
                AuditList::default(),
                CommandDocs {
                    about: Some("List visible audit events"),
                    long_about: Some(
                        "Lists visible audit events. The actor is the immediate origin of the mutation: user for a direct principal request, system for internal maintenance or recovery, and worker for asynchronous task execution. For worker events, provenance separately retains the root-task initiator.",
                    ),
                    ..CommandDocs::default()
                },
            ),
        )
        .add_command(
            &["audit"],
            catalog_command(
                "show",
                AuditShow::default(),
                CommandDocs {
                    about: Some("Show a single audit event by id"),
                    long_about: Some(
                        "Looks for a visible audit event by id. The root-task initiator's principal ID and name are promoted from provenance while the complete provenance object remains available. When before and after snapshots are available, the result includes a nested JSON diff. Pass --complete to include the full snapshots. User and collection names are resolved when the referenced resources are still available. The current hubuum_client does not expose a direct event-id endpoint, so this command scans recent visible audit pages until it finds the event.",
                    ),
                    examples: Some("12345\n--id 12345"),
                },
            ),
        )
        .add_command(
            &["audit"],
            catalog_command(
                "resource",
                AuditResource::default(),
                CommandDocs {
                    about: Some("Show audit events for a resource"),
                    long_about: Some(
                        "Lists audit events scoped to a resource such as a collection, class, object, user, group, template, or remote target.",
                    ),
                    examples: Some("--resource collection --name Math\n--resource object --class Hosts --name host.example.org"),
                },
            ),
        );
}

#[derive(Debug, Serialize, Deserialize, Clone, CommandArgs, Default)]
pub struct AuditList {
    #[option(
        long = "action",
        help = "Action filter",
        autocomplete = "event_actions"
    )]
    pub action: Option<String>,
    #[option(
        long = "actor-kind",
        help = "Immediate actor kind: user, system, or worker",
        autocomplete = "actor_kinds"
    )]
    pub actor_kind: Option<AuditActorKind>,
    #[option(long = "actor-user", help = "Actor user name")]
    pub actor_user: Option<String>,
    #[option(
        long = "collection",
        help = "Collection name",
        autocomplete = "collections"
    )]
    pub collection: Option<String>,
    #[option(long = "occurred-after", help = "Lower occurred_at bound")]
    pub occurred_after: Option<String>,
    #[option(long = "occurred-before", help = "Upper occurred_at bound")]
    pub occurred_before: Option<String>,
    #[option(long = "limit", help = "Page size (server maximum: 250)")]
    pub limit: Option<usize>,
    #[option(long = "sort", help = "Sort expression, e.g. -occurred_at")]
    pub sort: Option<String>,
    #[option(long = "cursor", help = "Cursor for the next page")]
    pub cursor: Option<String>,
    #[option(
        long = "all",
        help = "Fetch and buffer all result pages before applying pipelines",
        flag = "true"
    )]
    pub all: Option<bool>,
}

impl CliCommand for AuditList {
    const REAUTHENTICATION_RETRY: ReauthenticationRetry = ReauthenticationRetry::Safe;
    const EFFECTS: CommandEffects = CommandEffects::ReadOnly;

    fn execute(&self, services: &AppServices, tokens: &CommandTokenizer) -> Result<(), AppError> {
        let query = Self::parse_tokens(tokens)?;
        let input = AuditListInput {
            action: query.action,
            include_relations: false,
            actor_kind: query.actor_kind,
            actor_user_id: query
                .actor_user
                .as_deref()
                .map(|name| services.gateway().user_id_by_name(name))
                .transpose()?,
            collection_id: query
                .collection
                .as_deref()
                .map(|name| services.gateway().collection_id_by_name(name))
                .transpose()?,
            occurred_after: query.occurred_after,
            occurred_before: query.occurred_before,
            limit: normalize_server_page_size(query.limit)?,
            sort: query.sort,
            cursor: query.cursor,
            page_selection: PageSelection::from_all(query.all.unwrap_or(false)),
        };
        let events = services
            .gateway()
            .audit_events(&AuditScope::Global, &input)?;
        render_list_page(tokens, &events)
    }
}

#[derive(Debug, Serialize, Deserialize, Clone, CommandArgs, Default)]
pub struct AuditShow {
    #[option(long = "id", help = "Audit event ID", autocomplete = "audit_event_ids")]
    pub id: Option<AuditEventId>,
    #[option(
        long = "complete",
        help = "Include complete before and after snapshots",
        flag = true
    )]
    pub complete: bool,
}

impl CliCommand for AuditShow {
    const REAUTHENTICATION_RETRY: ReauthenticationRetry = ReauthenticationRetry::Safe;
    const EFFECTS: CommandEffects = CommandEffects::ReadOnly;

    fn execute(&self, services: &AppServices, tokens: &CommandTokenizer) -> Result<(), AppError> {
        let query = Self::parse_tokens(tokens)?;
        let id = required_option_or_pos(query.id, tokens, 0, "id")?;
        let event = services
            .gateway()
            .audit_event_by_id(id)?
            .into_audit_detail(query.complete);
        render_json_record(tokens, &event)
    }
}

#[derive(Debug, Serialize, Deserialize, Clone, CommandArgs, Default)]
pub struct AuditResource {
    #[option(
        long = "include-relations",
        help = "Include direct relation activity for a class or object, including deleted relations",
        flag = true
    )]
    pub include_relations: bool,
    #[option(
        long = "resource",
        help = "Resource: collection,class,object,user,group,template,remote-target",
        autocomplete = "audit_resources"
    )]
    pub resource: Option<AuditResourceKind>,
    #[option(
        long = "name",
        help = "Resource name",
        autocomplete = "audit_resource_names"
    )]
    pub name: Option<String>,
    #[option(
        long = "class",
        help = "Class name for object events",
        autocomplete = "classes"
    )]
    pub class: Option<String>,
    #[option(
        long = "action",
        help = "Action filter",
        autocomplete = "event_actions"
    )]
    pub action: Option<String>,
    #[option(
        long = "collection",
        help = "Collection name filter",
        autocomplete = "collections"
    )]
    pub collection: Option<String>,
    #[option(long = "limit", help = "Page size (server maximum: 250)")]
    pub limit: Option<usize>,
    #[option(long = "sort", help = "Sort expression, e.g. -occurred_at")]
    pub sort: Option<String>,
    #[option(long = "cursor", help = "Cursor for the next page")]
    pub cursor: Option<String>,
    #[option(
        long = "all",
        help = "Fetch and buffer all result pages before applying pipelines",
        flag = "true"
    )]
    pub all: Option<bool>,
}

impl CliCommand for AuditResource {
    const REAUTHENTICATION_RETRY: ReauthenticationRetry = ReauthenticationRetry::Safe;
    const EFFECTS: CommandEffects = CommandEffects::ReadOnly;

    fn execute(&self, services: &AppServices, tokens: &CommandTokenizer) -> Result<(), AppError> {
        let query = Self::parse_tokens(tokens)?;
        let resource = required_option(query.resource, "resource")?;
        if query.include_relations
            && !matches!(
                resource,
                AuditResourceKind::Class | AuditResourceKind::Object
            )
        {
            return Err(AppError::InvalidOption(
                "--include-relations requires --resource class or object".into(),
            ));
        }
        let scope = services.gateway().audit_scope_by_name(
            resource,
            query.name.as_deref(),
            query.class.as_deref(),
        )?;
        let events = services.gateway().audit_events(
            &scope,
            &AuditListInput {
                action: query.action,
                include_relations: query.include_relations,
                collection_id: query
                    .collection
                    .as_deref()
                    .map(|name| services.gateway().collection_id_by_name(name))
                    .transpose()?,
                limit: normalize_server_page_size(query.limit)?,
                sort: query.sort,
                cursor: query.cursor,
                page_selection: PageSelection::from_all(query.all.unwrap_or(false)),
                ..AuditListInput::default()
            },
        )?;

        render_list_page(tokens, &events)
    }
}
