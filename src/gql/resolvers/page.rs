use crate::{
    error::RtwalkError,
    gql::{
        comments, forums, posts,
        resolvers::{
            comments::MultipleCommentSelectCriteria, forums::MultipleForumSelectCriteria,
            posts::MultiplePostSelectCriteria, users::MultipleUserSelectCriteria,
        },
        state, user, users, Page, Role,
    },
    models::{comment::Comment, file::File, forum::Forum, post::Post, user::User},
};
use async_graphql::{ComplexObject, Context, ResultExt};

#[ComplexObject]
impl Page {
    async fn user(
        &self,
        ctx: &Context<'_>,
        criteria: MultipleUserSelectCriteria,
    ) -> async_graphql::Result<Vec<User>> {
        let state = state!(ctx);
        let users = users::fetch_users(state, criteria, &self.page_info)
            .await
            .extend_err(|_, _| {})?;
        Ok(users.into_iter().map(|x| x.into()).collect())
    }

    #[graphql(guard = Role::Authenticated)]
    async fn file(&self, ctx: &Context<'_>) -> async_graphql::Result<Vec<File>> {
        let state = state!(ctx);
        let user = user!(ctx);
        let entries = match state.op.list_with(&(user.id.to_string() + "/")).await {
            Ok(entries) => entries
                .into_iter()
                .filter(|f| f.metadata().is_file())
                .collect::<Vec<_>>(),
            Err(e) if e.kind() == opendal::ErrorKind::NotFound => vec![],
            Err(e) => return Err(RtwalkError::OpendalError(e)).extend_err(|_, _| {}),
        };

        if self.page_info.needs_page_info {
            self.page_info.set_total(entries.len() as u32);
        }

        let files = entries
            .into_iter()
            .skip(self.page_info.offset() as usize)
            .take(self.page_info.per_page as usize)
            .map(|f| File {
                loc: f.path().to_string(),
            })
            .collect();

        Ok(files)
    }

    async fn forum(
        &self,
        ctx: &Context<'_>,
        criteria: MultipleForumSelectCriteria,
    ) -> async_graphql::Result<Vec<Forum>> {
        let state = state!(ctx);
        let forums = forums::fetch_forums(state, criteria, &self.page_info)
            .await
            .extend_err(|_, _| {})?;
        Ok(forums.into_iter().map(|x| x.into()).collect())
    }

    async fn post(
        &self,
        ctx: &Context<'_>,
        criteria: MultiplePostSelectCriteria,
    ) -> async_graphql::Result<Vec<Post>> {
        let state = state!(ctx);
        let posts = posts::fetch_posts(state, criteria, &self.page_info)
            .await
            .extend_err(|_, _| {})?;
        Ok(posts.into_iter().map(|x| x.into()).collect())
    }

    async fn comment(
        &self,
        ctx: &Context<'_>,
        criteria: MultipleCommentSelectCriteria,
    ) -> async_graphql::Result<Vec<Comment>> {
        let state = state!(ctx);
        let comments = comments::fetch_comments(state, criteria, &self.page_info)
            .await
            .extend_err(|_, _| {})?;
        Ok(comments.into_iter().map(|x| x.into()).collect())
    }
}
