use std::{
    collections::HashSet,
    sync::atomic::{AtomicBool, AtomicU32},
};

use crate::{
    error::{Result, RtwalkError},
    models::{RtEvent, RtEventType},
    state::Auth,
};
use async_graphql::{
    scalar, Context, ErrorExtensions, Guard, MergedObject, Object, ResultExt, SimpleObject,
    Subscription,
};
use async_stream::stream;
use futures::Stream;
use rustis::commands::StringCommands;
use serde_json;
use tokio::sync::broadcast;
use tracing::warn;

pub mod comments;
pub mod forums;
pub mod posts;
pub mod resolvers;
pub mod users;

macro_rules! state {
    ($ctx: expr) => {{
        use crate::state::State;
        $ctx.data_unchecked::<State>()
    }};
}
use serde::{Deserialize, Serialize};
pub(crate) use state;

macro_rules! cookies {
    ($ctx: expr) => {{
        use tower_cookies::Cookies;
        $ctx.data_unchecked::<Cookies>()
    }};
}
pub(crate) use cookies;

macro_rules! user {
    ($ctx: expr) => {{
        use crate::state::Auth;
        $ctx.data_unchecked::<Auth>()
            .0
            .lock()
            .unwrap()
            .clone()
            .unwrap()
    }};
}
pub(crate) use user;

#[derive(Default)]
pub struct QueryRoot;

#[derive(SimpleObject, Clone)]
pub struct ApiInfo {
    pub major: u16,
    pub minor: u16,
    pub bugfix: u16,
    pub rte: String,
    pub vc: String,
}

#[derive(Eq, PartialEq, Copy, Clone)]
enum Role {
    Bot,             // Only bot
    UnAuthenticated, // Only unauthenticated
    Authenticated,   // Any authenticated user
    Human,           // Only human
    Admin,           // Only admin
}

impl Guard for Role {
    async fn check(&self, ctx: &Context<'_>) -> Result<()> {
        let state = state!(ctx);
        let cookies = ctx.data_unchecked::<tower_cookies::Cookies>();
        let jar = cookies.signed(&state.cookie_key);
        let token = jar.get("session");
        if let Some(token) = token {
            let user: Option<String> = state
                .redis
                .get(format!("auth_session:{}", token.value()))
                .await
                .map_err(|e| RtwalkError::RedisError(e))
                .extend_err(|_, _| {})?;
            if let Some(user) = user {
                let user: crate::models::user::User = serde_json::from_str(&user)
                    .map_err(|e| {
                        RtwalkError::ImpossibleError(
                            "Deserialization of User can't fail",
                            Some(e.into()),
                        )
                    })
                    .extend_err(|_, _| {})?;
                let permitted = match self {
                    Self::Admin => user.admin,
                    Self::Bot => user.bot,
                    Self::Human => !user.bot,
                    Self::Authenticated => true,
                    Self::UnAuthenticated => false,
                };
                if permitted {
                    *ctx.data_unchecked::<Auth>().0.lock().unwrap() = Some(user);
                    return Ok(());
                }
                return Err(crate::error::RtwalkError::UnauhorizedRequest
                    .extend()
                    .into());
            }
        }
        if *self == Self::UnAuthenticated {
            return Ok(());
        }
        return Err(crate::error::RtwalkError::UnauthenticatedRequest
            .extend()
            .into());
    }
}

#[derive(SimpleObject)]
#[graphql(complex, serial)]
pub struct Page {
    /// IMPORTANT: pageInfo must always be placed after your query
    page_info: PageInfo,
}

#[derive(SimpleObject, Default)]
pub struct PageInfo {
    #[graphql(skip)]
    pub page: u32,
    #[graphql(skip)]
    pub per_page: u32,
    #[graphql(skip)]
    needs_page_info: bool,
    total: TotalCount,
    has_next_page: HasNextPage,
}

impl PageInfo {
    pub fn offset(&self) -> u32 {
        self.page.saturating_sub(1).saturating_mul(self.per_page)
    }

    pub fn set_total(&self, total: u32) {
        self.total
            .0
            .store(total, std::sync::atomic::Ordering::Relaxed);
        let end = self.offset().saturating_add(self.per_page);
        self.has_next_page
            .0
            .store(total > end, std::sync::atomic::Ordering::Relaxed);
    }
}

#[derive(Serialize, Deserialize, Default)]
pub struct TotalCount(pub AtomicU32);
#[derive(Serialize, Deserialize, Default)]
pub struct HasNextPage(pub AtomicBool);

scalar!(TotalCount, "Int");
scalar!(HasNextPage, "Boolean");

#[Object]
impl QueryRoot {
    async fn info(&self, ctx: &Context<'_>) -> ApiInfo {
        let state = state!(ctx);
        state.info.clone()
    }

    #[graphql(name = "Page")]
    async fn page(
        &self,
        ctx: &Context<'_>,
        #[graphql(default = 1, validator(minimum = 1))] page: u32,
        #[graphql(default = 20, validator(minimum = 1, maximum = 100))] per_page: u32,
    ) -> Result<Page> {
        let mut needs_page_info = false;

        for field in ctx.look_ahead().selection_fields() {
            if field.name() == "Page" {
                let mut set_count = 0;
                for set in field.selection_set() {
                    if set.name() == "pageInfo" {
                        needs_page_info = true;
                    } else if set.name().contains("typename") {
                        // Ignore
                    } else {
                        set_count += 1;
                    }
                }
                if set_count > 1 {
                    return Err(RtwalkError::MultiplePageField).extend_err(|_, _| {});
                }
            }
        }
        Ok(Page {
            page_info: PageInfo {
                page,
                per_page,
                needs_page_info,
                ..Default::default()
            },
        })
    }
}

pub struct Subscription;

#[Subscription]
impl Subscription {
    async fn rte(
        &self,
        ctx: &Context<'_>,
        post_create: bool,
        post_update: bool,
        comment_create: bool,
        comment_update: bool,
    ) -> async_graphql::Result<impl Stream<Item = RtEvent>> {
        let state = state!(ctx);

        let mut allowed = HashSet::new();
        if post_create {
            allowed.insert(RtEventType::PostCreate);
        }
        if post_update {
            allowed.insert(RtEventType::PostEdit);
        }
        if comment_create {
            allowed.insert(RtEventType::CommentCreate);
        }
        if comment_update {
            allowed.insert(RtEventType::CommentEdit);
        }

        if allowed.is_empty() {
            return Err(RtwalkError::InvalidEventChannel).extend_err(|_, _| {});
        }

        let mut rx = state.rte_tx.subscribe();

        Ok(stream! {
            loop {
                match rx.recv().await {
                    Ok(event) => {
                        if allowed.contains(&event.ty) {
                            yield event;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        warn!("WebSocket RTE subscriber lagged, skipped {} events", skipped);
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        })
    }
}

#[derive(MergedObject, Default)]
#[graphql(name = "Query")]
pub struct MergedQueryRoot(
    QueryRoot,
    resolvers::users::UserQueryRoot,
    resolvers::forums::ForumQueryRoot,
    resolvers::posts::PostQueryRoot,
);

#[derive(MergedObject, Default)]
#[graphql(name = "Mutation")]
pub struct MergedMutationRoot(
    resolvers::users::UserMutationRoot,
    resolvers::forums::ForumMutationRoot,
    resolvers::posts::PostMutationRoot,
    resolvers::comments::CommentMutationRoot,
);
