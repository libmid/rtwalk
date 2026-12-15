use async_graphql::{Context, MaybeUndefined, Object, OneofObject, ResultExt, Upload};

use crate::{
    config,
    error::RtwalkError,
    gql::{forums, state, user},
    models::{
        file::{File, FileOps},
        forum::{DBForum, Forum},
        Key,
    },
};

use super::super::Role;

#[derive(Default)]
pub struct ForumMutationRoot;

#[Object]
impl ForumMutationRoot {
    #[graphql(guard = Role::Human)]
    async fn create_forum(
        &self,
        ctx: &Context<'_>,
        #[graphql(validator(min_length = 3, max_length = 20, regex = r"^[a-z0-9_]+$"))]
        name: String,
    ) -> async_graphql::Result<Forum> {
        let user = user!(ctx);
        let state = state!(ctx);

        let forum = forums::create_forum(&state, name.into(), user.id)
            .await
            .extend_err(|_, _| {})?;

        Ok(forum.into())
    }

    #[graphql(guard = Role::Human)]
    async fn update_forum<'r>(
        &self,
        ctx: &Context<'r>,
        forum_id: Key,
        #[graphql(validator(min_length = 3, max_length = 20, regex = r"^[a-z0-9_]+$"))]
        name: Option<String>,
        display_name: Option<String>,
        description: MaybeUndefined<String>,
        icon: MaybeUndefined<Upload>,
        banner: MaybeUndefined<Upload>,
    ) -> async_graphql::Result<Forum> {
        let state = state!(ctx);
        let user = user!(ctx);

        let forum: Option<DBForum> = state
            .db
            .select(("forum", forum_id.0))
            .await
            .map_err(RtwalkError::from)
            .extend_err(|_, _| {})?;

        if let Some(mut forum) = forum {
            if user.id.0 != forum.owner.key {
                return Err(RtwalkError::UnauhorizedRequest).extend_err(|_, _| {});
            }

            if let Some(ref new_name) = name {
                if new_name != &forum.name {
                    let mut exists = state
                        .db
                        .query("SELECT 1 FROM forum WHERE name = $name AND id != $id")
                        .bind(("name", new_name.clone()))
                        .bind(("id", forum.id.clone()))
                        .await
                        .map_err(RtwalkError::from)
                        .extend_err(|_, _| {})?;
                    let name_exists: Option<u64> = exists
                        .take((0, "1"))
                        .map_err(RtwalkError::from)
                        .extend_err(|_, _| {})?;
                    if name_exists.is_some() {
                        return Err(RtwalkError::ForumAlreadyExists).extend_err(|_, _| {});
                    }
                }
            }

            if let Some(name) = name {
                forum.name = name;
            }

            if let Some(display_name) = display_name {
                forum.display_name = display_name;
            }

            if description.is_null() {
                forum.description = None;
            } else if let MaybeUndefined::Value(description) = description {
                forum.description = Some(description);
            }

            let mut old_files_to_delete: Vec<File> = vec![];
            let mut new_files_saved: Vec<File> = vec![];

            if icon.is_null() {
                if let Some(old_icon) = forum.icon.take() {
                    old_files_to_delete.push(old_icon);
                }
            } else if let MaybeUndefined::Value(v) = icon {
                let mut upload_value = v.value(&ctx)?;
                if upload_value.size()? > config::MAX_UPLOAD_SIZE {
                    for f in &new_files_saved {
                        let _ = f.delete(&state.op).await;
                    }
                    return Err(RtwalkError::MaxUploadSizeExceeded).extend_err(|_, _| {});
                }

                let icon_file =
                    File::for_owner(&Key(forum.id.key.clone()), &upload_value.filename);
                if let Err(e) = icon_file.save(&state.op, &mut upload_value).await {
                    for f in &new_files_saved {
                        let _ = f.delete(&state.op).await;
                    }
                    return Err(e).extend_err(|_, _| {});
                }
                new_files_saved.push(icon_file.clone());
                if let Some(old_icon) = forum.icon.replace(icon_file) {
                    old_files_to_delete.push(old_icon);
                }
            }

            if banner.is_null() {
                if let Some(old_banner) = forum.banner.take() {
                    old_files_to_delete.push(old_banner);
                }
            } else if let MaybeUndefined::Value(v) = banner {
                let mut upload_value = v.value(&ctx)?;
                if upload_value.size()? > config::MAX_UPLOAD_SIZE {
                    for f in &new_files_saved {
                        let _ = f.delete(&state.op).await;
                    }
                    return Err(RtwalkError::MaxUploadSizeExceeded).extend_err(|_, _| {});
                }

                let banner_file =
                    File::for_owner(&Key(forum.id.key.clone()), &upload_value.filename);
                if let Err(e) = banner_file.save(&state.op, &mut upload_value).await {
                    for f in &new_files_saved {
                        let _ = f.delete(&state.op).await;
                    }
                    return Err(e).extend_err(|_, _| {});
                }
                new_files_saved.push(banner_file.clone());
                if let Some(old_banner) = forum.banner.replace(banner_file) {
                    old_files_to_delete.push(old_banner);
                }
            }

            let res: Option<DBForum> = match state.db.update(&forum.id).content(forum).await {
                Ok(res) => res,
                Err(e) => {
                    for f in &new_files_saved {
                        let _ = f.delete(&state.op).await;
                    }
                    return Err(RtwalkError::from(e)).extend_err(|_, _| {});
                }
            };

            for old_file in &old_files_to_delete {
                old_file.delete(&state.op).await.extend_err(|_, _| {})?;
            }

            Ok(res.expect("Forum exists").into())
        } else {
            Err(RtwalkError::ForumNotFound).extend_err(|_, _| {})
        }
    }

    // #[graphql(guard = Role::Human)]
    // async fn add_moderator<'r>(
    //     &self,
    //     ctx: &Context<'r>,
    //     forum_id: Key,
    //     mod_id: Key,
    // ) -> async_graphql::Result<String> {
    //     let state = state!(ctx);
    //     let user = user!(ctx);

    //     let forum: Option<DBForum> = state.db.select(("forum", forum_id.0)).await?;
    //     let new_mod: Option<DBUser> = state.db.select(("user", mod_id.0)).await?;

    //     todo!()
    // }
}

#[derive(Default)]
pub struct ForumQueryRoot;

#[derive(OneofObject)]
pub enum ForumSelectCriteria {
    Id(String),
    Name(String),
}

#[derive(OneofObject)]
pub enum MultipleForumSelectCriteria {
    Ids(Vec<String>),
    Names(Vec<String>),
    Search(String),
}

#[Object]
impl ForumQueryRoot {
    async fn forum<'r>(
        &self,
        ctx: &Context<'r>,
        criteria: ForumSelectCriteria,
    ) -> async_graphql::Result<Option<Forum>> {
        let state = state!(ctx);

        let forum = forums::fetch_forum(state, criteria)
            .await
            .extend_err(|_, _| {})?;

        Ok(forum.map(|x| x.into()))
    }
}
