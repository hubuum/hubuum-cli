use cli_command_derive::CommandArgs;
use hubuum_client::{GroupId, PrincipalId};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::builder::{catalog_command, CommandDocs};
use super::{
    build_list_query, contains_clause, desired_format, render_list_page, required_option_or_pos,
    response_format, CliCommand, PageSelection,
};
use crate::autocomplete::{group_sort, group_where, groups, service_accounts, users};
use crate::catalog::{CommandCatalogBuilder, CommandEffects};

use crate::domain::GroupDetails;
use crate::errors::{AppError, ReauthenticationRetry};
use crate::formatting::{append_json_message, OutputFormatter};
use crate::models::OutputFormat;
use crate::output::append_json_line;
use crate::services::{AppServices, CreateGroupInput, GroupUpdateInput};
use crate::tokenizer::CommandTokenizer;

pub(crate) fn register_commands(builder: &mut CommandCatalogBuilder) {
    builder.add_command(&["group","member"],catalog_command("add",GroupMemberAdd::default(),CommandDocs {
        about:Some("Add a principal by immutable ID to a manually managed group"),
        long_about:Some("Supports external human principals without ambiguous name lookup. Group managed_by and identity_scope identify ownership; provider-managed groups and their memberships are read-only. Independent restored membership-source history is not enumerated by the current read API."),
        ..Default::default()
    }));
    builder.add_command(&["group","member"],catalog_command("remove",GroupMemberRemove::default(),CommandDocs {
        about:Some("Remove a manual principal membership by group and principal ID"),
        long_about:Some("Only manually managed groups may be edited. Removing a manual grant does not remove independent provider-owned grants; upstream memberships remain controlled by their provider."),
        ..Default::default()
    }));

    builder
        .add_command(
            &["group"],
            catalog_command(
                "create",
                GroupNew::default(),
                CommandDocs {
                    about: Some("Create a group"),
                    ..CommandDocs::default()
                },
            ),
        )
        .add_command(
            &["group"],
            catalog_command(
                "list",
                GroupList::default(),
                CommandDocs {
                    about: Some("List groups"),
                    ..CommandDocs::default()
                },
            ),
        )
        .add_command(
            &["group"],
            catalog_command(
                "add_user",
                GroupAddUser::default(),
                CommandDocs {
                    about: Some("Add a user to a group"),
                    ..CommandDocs::default()
                },
            ),
        )
        .add_command(
            &["group"],
            catalog_command(
                "remove_user",
                GroupRemoveUser::default(),
                CommandDocs {
                    about: Some("Remove a user from a group"),
                    ..CommandDocs::default()
                },
            ),
        )
        .add_command(
            &["group"],
            catalog_command(
                "add_service_account",
                GroupAddServiceAccount::default(),
                CommandDocs {
                    about: Some("Add a service account to a group"),
                    ..CommandDocs::default()
                },
            ),
        )
        .add_command(
            &["group"],
            catalog_command(
                "remove_service_account",
                GroupRemoveServiceAccount::default(),
                CommandDocs {
                    about: Some("Remove a service account from a group"),
                    ..CommandDocs::default()
                },
            ),
        )
        .add_command(
            &["group"],
            catalog_command(
                "show",
                GroupInfo::default(),
                CommandDocs {
                    about: Some("Show group details"),
                    ..CommandDocs::default()
                },
            ),
        )
        .add_command(
            &["group"],
            catalog_command(
                "modify",
                GroupModify::default(),
                CommandDocs {
                    about: Some("Modify a group"),
                    long_about: Some("Update an existing group by group name."),
                    examples: Some(
                        r#"modify my-group --rename other-group
modify --groupname my-group --description "Updated description""#,
                    ),
                },
            ),
        );
}

#[derive(Debug, Serialize, Deserialize, Clone, CommandArgs, Default)]
pub struct GroupNew {
    #[option(short = "g", long = "groupname", help = "Name of the group")]
    pub groupname: String,
    #[option(short = "d", long = "description", help = "Description of the group")]
    pub description: String,
}

impl CliCommand for GroupNew {
    fn execute(&self, services: &AppServices, tokens: &CommandTokenizer) -> Result<(), AppError> {
        let new = Self::parse_tokens(tokens)?;
        let group = services.gateway().create_group(CreateGroupInput {
            groupname: new.groupname,
            description: new.description,
        })?;

        match desired_format(tokens)? {
            OutputFormat::Json => group.format_json_noreturn()?,
            OutputFormat::Text => group.format_noreturn()?,
        }

        Ok(())
    }
}

#[derive(Debug, Serialize, Deserialize, Clone, CommandArgs, Default)]
pub struct GroupAddUser {
    #[option(
        short = "g",
        long = "groupname",
        help = "Name of the group",
        autocomplete = "groups"
    )]
    pub groupname: String,
    #[option(
        short = "u",
        long = "username",
        help = "Username to add to the group",
        autocomplete = "users"
    )]
    pub username: String,
}
impl CliCommand for GroupAddUser {
    fn execute(&self, services: &AppServices, tokens: &CommandTokenizer) -> Result<(), AppError> {
        let new = Self::parse_tokens(tokens)?;
        services
            .gateway()
            .add_user_to_group(&new.groupname, &new.username)?;

        let message = format!("User '{}' added to group '{}'", new.username, new.groupname);

        append_json_message(&message)?;

        Ok(())
    }
}

#[derive(Debug, Serialize, Deserialize, Clone, CommandArgs, Default)]
pub struct GroupRemoveUser {
    #[option(
        short = "g",
        long = "groupname",
        help = "Name of the group",
        autocomplete = "groups"
    )]
    pub groupname: String,
    #[option(
        short = "u",
        long = "username",
        help = "Username to remove from the group",
        autocomplete = "users"
    )]
    pub username: String,
}
impl CliCommand for GroupRemoveUser {
    fn execute(&self, services: &AppServices, tokens: &CommandTokenizer) -> Result<(), AppError> {
        let new = Self::parse_tokens(tokens)?;
        services
            .gateway()
            .remove_user_from_group(&new.groupname, &new.username)?;

        let message = format!(
            "User '{}' removed from group '{}'",
            new.username, new.groupname
        );

        append_json_message(&message)?;

        Ok(())
    }
}

#[derive(Debug, Serialize, Deserialize, Clone, CommandArgs, Default)]
pub struct GroupAddServiceAccount {
    #[option(
        short = "g",
        long = "groupname",
        help = "Name of the group",
        autocomplete = "groups"
    )]
    pub groupname: String,
    #[option(
        short = "n",
        long = "name",
        help = "Name of the service account to add to the group",
        autocomplete = "service_accounts"
    )]
    pub name: String,
}

impl CliCommand for GroupAddServiceAccount {
    fn execute(&self, services: &AppServices, tokens: &CommandTokenizer) -> Result<(), AppError> {
        let new = Self::parse_tokens(tokens)?;
        services
            .gateway()
            .add_service_account_to_group(&new.groupname, &new.name)?;

        let message = format!(
            "Service account '{}' added to group '{}'",
            new.name, new.groupname
        );

        append_json_message(&message)?;

        Ok(())
    }
}

#[derive(Debug, Serialize, Deserialize, Clone, CommandArgs, Default)]
pub struct GroupRemoveServiceAccount {
    #[option(
        short = "g",
        long = "groupname",
        help = "Name of the group",
        autocomplete = "groups"
    )]
    pub groupname: String,
    #[option(
        short = "n",
        long = "name",
        help = "Name of the service account to remove from the group",
        autocomplete = "service_accounts"
    )]
    pub name: String,
}

impl CliCommand for GroupRemoveServiceAccount {
    fn execute(&self, services: &AppServices, tokens: &CommandTokenizer) -> Result<(), AppError> {
        let new = Self::parse_tokens(tokens)?;
        services
            .gateway()
            .remove_service_account_from_group(&new.groupname, &new.name)?;

        let message = format!(
            "Service account '{}' removed from group '{}'",
            new.name, new.groupname
        );

        append_json_message(&message)?;

        Ok(())
    }
}

#[derive(Debug, Serialize, Deserialize, Clone, CommandArgs, Default)]
pub struct GroupInfo {
    #[option(
        short = "g",
        long = "groupname",
        help = "Name of the group",
        autocomplete = "groups"
    )]
    pub groupname: String,
}
impl CliCommand for GroupInfo {
    const REAUTHENTICATION_RETRY: ReauthenticationRetry = ReauthenticationRetry::Safe;
    const EFFECTS: CommandEffects = CommandEffects::ReadOnly;

    fn execute(&self, services: &AppServices, tokens: &CommandTokenizer) -> Result<(), AppError> {
        let new = Self::parse_tokens(tokens)?;
        let details: GroupDetails = services.gateway().group_details(&new.groupname)?;

        match response_format(tokens)? {
            OutputFormat::Json => append_json_line(&details)?,
            OutputFormat::Text => {
                details.group.format()?;
                details.members.format_noreturn()?
            }
        }

        Ok(())
    }
}

#[derive(Debug, Serialize, Deserialize, Clone, CommandArgs, Default)]
pub struct GroupModify {
    #[option(
        short = "g",
        long = "groupname",
        help = "Name of the group",
        autocomplete = "groups"
    )]
    pub groupname: Option<String>,
    #[option(short = "r", long = "rename", help = "Rename the group")]
    pub rename: Option<String>,
    #[option(short = "d", long = "description", help = "Description of the group")]
    pub description: Option<String>,
}

impl CliCommand for GroupModify {
    fn execute(&self, services: &AppServices, tokens: &CommandTokenizer) -> Result<(), AppError> {
        let query = Self::parse_tokens(tokens)?;
        let groupname = required_option_or_pos(query.groupname, tokens, 0, "groupname")?;

        let group = services.gateway().update_group(GroupUpdateInput {
            groupname,
            rename: query.rename,
            description: query.description,
        })?;

        match desired_format(tokens)? {
            OutputFormat::Json => group.format_json_noreturn()?,
            OutputFormat::Text => group.format_noreturn()?,
        }

        Ok(())
    }
}

#[derive(Debug, Serialize, Deserialize, Clone, CommandArgs, Default)]
pub struct GroupList {
    #[option(short = "g", long = "groupname", help = "Name of the group")]
    pub name: Option<String>,
    #[option(short = "d", long = "description", help = "Description of the group")]
    pub description: Option<String>,
    #[option(
        long = "where",
        help = "Filter clause: 'field op value'",
        nargs = 3,
        autocomplete = "group_where"
    )]
    pub where_clauses: Vec<String>,
    #[option(
        long = "sort",
        help = "Sort clause: 'field asc|desc'",
        nargs = 2,
        autocomplete = "group_sort"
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

impl CliCommand for GroupList {
    const REAUTHENTICATION_RETRY: ReauthenticationRetry = ReauthenticationRetry::Safe;
    const EFFECTS: CommandEffects = CommandEffects::ReadOnly;

    fn execute(&self, services: &AppServices, tokens: &CommandTokenizer) -> Result<(), AppError> {
        let query = Self::parse_tokens(tokens)?;
        let list_query = build_list_query(
            &query.where_clauses,
            &query.sort_clauses,
            query.limit,
            query.cursor,
            query.include_total.unwrap_or(false),
            [
                query.name.map(|value| contains_clause("groupname", value)),
                query
                    .description
                    .map(|value| contains_clause("description", value)),
            ]
            .into_iter()
            .flatten(),
        )?
        .page_selection(PageSelection::from_all(query.all.unwrap_or(false)));
        let groups = services.gateway().list_groups(&list_query)?;
        render_list_page(tokens, &groups)
    }
}

#[cfg(test)]
mod tests {
    use crate::commands::command_options;
    use crate::errors::AppError;
    use crate::tokenizer::CommandTokenizer;

    use super::{GroupAddServiceAccount, GroupList, GroupRemoveServiceAccount};

    #[test]
    fn simple_group_alias_still_parses() {
        let tokens = CommandTokenizer::new(
            "group list --groupname admins",
            "list",
            &command_options::<GroupList>(),
        )
        .expect("tokenization should succeed");
        let parsed = GroupList::parse_tokens(&tokens).expect("group list should parse");

        assert_eq!(parsed.name.as_deref(), Some("admins"));
    }

    #[test]
    fn double_underscore_flags_are_rejected() {
        let tokens = CommandTokenizer::new(
            "group list --groupname__startswith adm",
            "list",
            &command_options::<GroupList>(),
        )
        .expect("tokenization should succeed");
        let err = GroupList::parse_tokens(&tokens).expect_err("removed flag should be rejected");

        assert!(matches!(err, AppError::InvalidOption(_)));
    }

    #[test]
    fn service_account_membership_commands_parse_explicit_names() {
        let add_tokens = CommandTokenizer::new(
            "group add_service_account --groupname automation --name ansible-facts",
            "add_service_account",
            &command_options::<GroupAddServiceAccount>(),
        )
        .expect("tokenization should succeed");
        let add = GroupAddServiceAccount::parse_tokens(&add_tokens)
            .expect("add_service_account should parse");

        assert_eq!(add.groupname, "automation");
        assert_eq!(add.name, "ansible-facts");

        let remove_tokens = CommandTokenizer::new(
            "group remove_service_account -g automation -n ansible-facts",
            "remove_service_account",
            &command_options::<GroupRemoveServiceAccount>(),
        )
        .expect("tokenization should succeed");
        let remove = GroupRemoveServiceAccount::parse_tokens(&remove_tokens)
            .expect("remove_service_account should parse");

        assert_eq!(remove.groupname, "automation");
        assert_eq!(remove.name, "ansible-facts");
    }
}

#[derive(Clone, Default, CommandArgs)]
struct GroupMemberAdd {
    #[option(long = "group-id", help = "ID of a manually managed group")]
    group_id: Option<i32>,
    #[option(
        long = "principal-id",
        help = "Immutable principal ID from whoami or user/service-account details"
    )]
    principal_id: Option<i32>,
}
impl CliCommand for GroupMemberAdd {
    fn execute(&self, services: &AppServices, tokens: &CommandTokenizer) -> Result<(), AppError> {
        let query = Self::parse_tokens(tokens)?;
        let group = GroupId::new(
            query
                .group_id
                .ok_or_else(|| AppError::MissingOptions(vec!["group-id".into()]))?,
        )?;
        let principal = PrincipalId::new(
            query
                .principal_id
                .ok_or_else(|| AppError::MissingOptions(vec!["principal-id".into()]))?,
        )?;
        services
            .gateway()
            .add_principal_membership(group, principal)?;
        super::admin::render_structured_value(
            json!({"group_id":group,"principal_id":principal,"action":"added","management":"manual"}),
            response_format(tokens)?,
        )
    }
}

#[derive(Clone, Default, CommandArgs)]
struct GroupMemberRemove {
    #[option(long = "group-id", help = "ID of a manually managed group")]
    group_id: Option<i32>,
    #[option(
        long = "principal-id",
        help = "Immutable principal ID from whoami or user/service-account details"
    )]
    principal_id: Option<i32>,
}
impl CliCommand for GroupMemberRemove {
    fn execute(&self, services: &AppServices, tokens: &CommandTokenizer) -> Result<(), AppError> {
        let query = Self::parse_tokens(tokens)?;
        let group = GroupId::new(
            query
                .group_id
                .ok_or_else(|| AppError::MissingOptions(vec!["group-id".into()]))?,
        )?;
        let principal = PrincipalId::new(
            query
                .principal_id
                .ok_or_else(|| AppError::MissingOptions(vec!["principal-id".into()]))?,
        )?;
        services
            .gateway()
            .remove_principal_membership(group, principal)?;
        super::admin::render_structured_value(
            json!({"group_id":group,"principal_id":principal,"action":"removed","management":"manual"}),
            response_format(tokens)?,
        )
    }
}
