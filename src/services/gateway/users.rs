use super::credential_approvals::send_approved;
use chrono::NaiveDateTime;
use hubuum_client::{CredentialOperation, FilterOperator, TokenId, UserPatch, UserPost};

use crate::diagnostics::client_call;
use crate::domain::{
    CreatedUser, IssuedTokenRecord, PrincipalTokenDetailsRecord, PrincipalTokenRecord, UserRecord,
};
use crate::errors::AppError;
use crate::list_query::{
    fetch_query_results, validate_filter_clauses, validate_sort_clauses, FilterFieldSpec,
    FilterOperatorProfile, FilterValueProfile, ListQuery, PagedResult, SortFieldSpec,
};

use super::shared::required_entity_tag;
use super::{
    principal_tokens::find_source_token, CloneTokenInput, CloneTokenOutcome, HubuumGateway,
    NewTokenInput, RenewTokenInput, SourceTokenRevocation, TokenStateFilter,
};

#[derive(Debug, Clone, Default)]
pub struct UserFilter {
    pub username: Option<String>,
    pub email: Option<String>,
    pub created_at: Option<NaiveDateTime>,
    pub updated_at: Option<NaiveDateTime>,
}

#[derive(Debug, Clone)]
pub struct CreateUserInput {
    pub username: String,
    pub email: Option<String>,
    pub password: String,
}

#[derive(Debug, Clone)]
pub struct UserUpdateInput {
    pub username: String,
    pub rename: Option<String>,
    pub email: Option<String>,
}

impl HubuumGateway {
    pub fn list_user_names(&self) -> Result<Vec<String>, AppError> {
        Ok(self
            .list_users(&ListQuery {
                limit: Some(200.try_into().expect("positive page size")),
                ..ListQuery::default()
            })?
            .items
            .into_iter()
            .map(|user| user.0.name)
            .collect())
    }

    pub fn create_user(&self, input: CreateUserInput) -> Result<CreatedUser, AppError> {
        let client = self.client();
        let request = UserPost {
            name: input.username.clone(),
            password: input.password.clone(),
            email: input.email,
            identity_scope: None,
            proper_name: None,
        };
        let user = match client_call("users.create_raw", || {
            client.users().create_raw(request.clone())
        }) {
            Ok(user) => user,
            Err(error) if error.is_reauthentication_required() => {
                send_approved(self.approval_source().approve(
                    &client,
                    CredentialOperation::create_user(request),
                    &format!("Create local user {}", input.username),
                )?)?
            }
            Err(error) => return Err(error.into()),
        };

        Ok(CreatedUser {
            user: UserRecord::from(user),
            password: input.password,
        })
    }

    pub fn find_user(&self, filter: UserFilter) -> Result<UserRecord, AppError> {
        let mut search = self.client().users().query();
        if let Some(username) = filter.username {
            search = search.filter(
                "name",
                FilterOperator::Equals { is_negated: false },
                username,
            );
        }
        if let Some(email) = filter.email {
            search = search.filter("email", FilterOperator::Equals { is_negated: false }, email);
        }
        if let Some(created_at) = filter.created_at {
            search = search.filter(
                "created_at",
                FilterOperator::Equals { is_negated: false },
                created_at.to_string(),
            );
        }
        if let Some(updated_at) = filter.updated_at {
            search = search.filter(
                "updated_at",
                FilterOperator::Equals { is_negated: false },
                updated_at.to_string(),
            );
        }
        let user = client_call("users.one", || search.one())?;
        Ok(UserRecord::from(user))
    }

    pub fn list_users(&self, query: &ListQuery) -> Result<PagedResult<UserRecord>, AppError> {
        let validated = validate_filter_clauses(&query.filters, USER_FILTER_SPECS)?;
        let validated_sorts = validate_sort_clauses(&query.sorts, USER_SORT_SPECS)?;
        let filters = validated
            .iter()
            .map(|clause| self.resolve_validated_filter(clause))
            .collect::<Result<Vec<_>, _>>()?;

        let mut query_op = self.client().users().query();
        for filter in filters {
            query_op = query_op.filter(&filter.key, filter.operator, &filter.value);
        }

        let page = fetch_query_results(query_op, query, &validated_sorts)?;
        Ok(page.map(UserRecord::from))
    }

    pub fn delete_user(&self, username: &str) -> Result<(), AppError> {
        let user = client_call("users.get_by_name", || {
            self.client().users().get_by_name(username)
        })?;
        client_call("users.delete", || self.client().users().delete(user.id()))?;
        Ok(())
    }

    pub fn update_user(&self, input: UserUpdateInput) -> Result<UserRecord, AppError> {
        // The principal model does not expose username renaming via the user
        // update body (`UserPatch` excludes `name`; renaming lives on the principal).
        // Reject `--rename` explicitly rather than silently ignoring it.
        if input.rename.is_some() {
            return Err(AppError::CommandExecutionError(
                "renaming a user is not supported by the server in this version".into(),
            ));
        }

        let handle = client_call("users.get_by_name", || {
            self.client().users().get_by_name(&input.username)
        })?;
        let updated = client_call("users.update.send", || {
            self.client()
                .users()
                .update(handle.id())
                .params(UserPatch {
                    email: input.email,
                    proper_name: None,
                })
                .send()
        })?;

        Ok(UserRecord::from(updated))
    }

    pub fn user_tokens(
        &self,
        username: &str,
        state: Option<TokenStateFilter>,
    ) -> Result<Vec<PrincipalTokenRecord>, AppError> {
        let handle = client_call("users.get_by_name", || {
            self.client().users().get_by_name(username)
        })?;
        let tokens = match state {
            Some(state) => client_call("users.all", || {
                handle.tokens_request_state(state.into()).all()
            })?,
            None => client_call("users.tokens", || handle.tokens())?,
        };
        Ok(tokens.into_iter().map(PrincipalTokenRecord::from).collect())
    }

    pub fn list_user_token_ids(&self, username: &str) -> Result<Vec<String>, AppError> {
        let handle = client_call("users.get_by_name", || {
            self.client().users().get_by_name(username)
        })?;
        Ok(client_call("users.tokens", || handle.tokens())?
            .into_iter()
            .map(|token| token.id.to_string())
            .collect())
    }

    pub fn user_token(
        &self,
        username: &str,
        token_id: TokenId,
    ) -> Result<PrincipalTokenDetailsRecord, AppError> {
        let handle = client_call("users.get_by_name", || {
            self.client().users().get_by_name(username)
        })?;
        self.principal_token_details(client_call("users.tokens", || handle.tokens())?, token_id)
    }

    pub fn user_token_create(
        &self,
        username: &str,
        input: NewTokenInput,
    ) -> Result<IssuedTokenRecord, AppError> {
        let client = self.client();
        let handle = client_call("users.get_by_name", || client.users().get_by_name(username))?;
        let request = input.into_request()?;
        let token = match client_call("users.tokens_create_token", || {
            handle.tokens_create_token(request.clone())
        }) {
            Ok(token) => token,
            Err(error) if error.is_reauthentication_required() => {
                self.create_approved_token(&client, handle.id().into(), request)?
            }
            Err(error) => return Err(error.into()),
        };
        Ok(token.into())
    }

    pub fn user_token_renew(
        &self,
        username: &str,
        token_id: TokenId,
        input: RenewTokenInput,
    ) -> Result<IssuedTokenRecord, AppError> {
        let client = self.client();
        let handle = client_call("users.get_by_name", || client.users().get_by_name(username))?;
        let request = input.into_request();
        let token = match client_call("users.token_renew", || {
            handle.token_renew(token_id, request.clone())
        }) {
            Ok(token) => token,
            Err(error) if error.is_reauthentication_required() => {
                self.renew_approved_token(&client, handle.id().into(), token_id, request)?
            }
            Err(error) => return Err(error.into()),
        };
        Ok(token.into())
    }

    pub fn user_token_clone(
        &self,
        username: &str,
        input: &CloneTokenInput,
    ) -> Result<CloneTokenOutcome, AppError> {
        let client = self.client();
        let handle = client_call("users.get_by_name", || client.users().get_by_name(username))?;
        let source_token_id = input.source_token_id();
        let source = find_source_token(
            client_call("users.tokens", || handle.tokens())?,
            source_token_id,
        )?;
        let request = input.request_for(&source)?;
        let token = match client_call("users.tokens_create_token", || {
            handle.tokens_create_token(request.clone())
        }) {
            Ok(token) => token,
            Err(error) if error.is_reauthentication_required() => {
                self.create_approved_token(&client, handle.id().into(), request)?
            }
            Err(error) => return Err(error.into()),
        };
        let issued_token = token.into();
        let source_revocation = if input.should_revoke_source() {
            let revoke_result = (|| -> Result<(), AppError> {
                let current = client_call("users.token", || handle.token(source_token_id))?;
                let etag = required_entity_tag(current.etag(), "user token")?;
                client_call("users.token_revoke_if_match", || {
                    handle.token_revoke_if_match(source_token_id, &etag)
                })
                .map_err(AppError::from)
            })();
            match revoke_result {
                Ok(()) => SourceTokenRevocation::Revoked,
                Err(error) => SourceTokenRevocation::Failed(error.to_string()),
            }
        } else {
            SourceTokenRevocation::NotRequested
        };

        Ok(CloneTokenOutcome::new(
            issued_token,
            source_token_id,
            source_revocation,
        ))
    }

    pub fn user_token_revoke(&self, username: &str, token_id: i32) -> Result<(), AppError> {
        let token_id = TokenId::new(token_id)?;
        let handle = client_call("users.get_by_name", || {
            self.client().users().get_by_name(username)
        })?;
        let current = client_call("users.token", || handle.token(token_id))?;
        let etag = required_entity_tag(current.etag(), "user token")?;
        client_call("users.token_revoke_if_match", || {
            handle.token_revoke_if_match(token_id, &etag)
        })?;
        Ok(())
    }

    pub fn set_user_password(&self, username: &str, password: &str) -> Result<(), AppError> {
        let client = self.client();
        let handle = client_call("users.get_by_name", || client.users().get_by_name(username))?;
        match client_call("users.set_password", || handle.set_password(password)) {
            Ok(()) => Ok(()),
            Err(error) if error.is_reauthentication_required() => {
                send_approved(self.approval_source().approve(
                    &client,
                    CredentialOperation::set_password(handle.id(), password),
                    &format!("Change password for user {username}"),
                )?)?;
                Ok(())
            }
            Err(error) => Err(error.into()),
        }
    }
}

pub(crate) const USER_FILTER_SPECS: &[FilterFieldSpec] = &[
    FilterFieldSpec::new(
        "id",
        "id",
        FilterOperatorProfile::NumericOrDate,
        FilterValueProfile::Integer,
    ),
    FilterFieldSpec::new(
        "username",
        "username",
        FilterOperatorProfile::String,
        FilterValueProfile::String,
    ),
    FilterFieldSpec::new(
        "email",
        "email",
        FilterOperatorProfile::String,
        FilterValueProfile::String,
    ),
    FilterFieldSpec::new(
        "created_at",
        "created_at",
        FilterOperatorProfile::NumericOrDate,
        FilterValueProfile::DateTime,
    ),
    FilterFieldSpec::new(
        "updated_at",
        "updated_at",
        FilterOperatorProfile::NumericOrDate,
        FilterValueProfile::DateTime,
    ),
];

pub(crate) const USER_SORT_SPECS: &[SortFieldSpec] = &[
    SortFieldSpec::new("id", "id"),
    SortFieldSpec::new("username", "username"),
    SortFieldSpec::new("email", "email"),
    SortFieldSpec::new("created_at", "created_at"),
    SortFieldSpec::new("updated_at", "updated_at"),
];
