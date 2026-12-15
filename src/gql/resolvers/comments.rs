use async_graphql::{Context, MaybeUndefined, Object, OneofObject, ResultExt, Upload};
use chrono::Utc;
use rustis::commands::PubSubCommands;

use crate::{
    config,
    error::RtwalkError,
    gql::{comments, state, user},
    models::{
        comment::{Comment, DBComment},
        file::{File, FileOps},
        forum::DBForum,
        post::DBPost,
        CommentCreateEvent, CommentEditEvent, Key, RtEvent, RtEventData, RtEventType,
    },
};

use super::super::Role;

#[derive(Default)]
pub struct CommentMutationRoot;

#[Object]
impl CommentMutationRoot {
    #[graphql(guard = Role::Authenticated)]
    async fn create_comment(
        &self,
        ctx: &Context<'_>,
        post: Key,
        #[graphql(validator(min_length = 1, max_length = 1_000))] content: Option<String>,
        attachments: Vec<Upload>,
    ) -> async_graphql::Result<Comment> {
        let user = user!(ctx);
        let state = state!(ctx);

        let post_record: Option<DBPost> = state
            .db
            .select(("post", post.0.clone()))
            .await
            .map_err(RtwalkError::from)
            .extend_err(|_, _| {})?;
        let post_record = post_record
            .ok_or(RtwalkError::PostNotFound)
            .extend_err(|_, _| {})?;
        if post_record.locked && !user.admin {
            return Err(RtwalkError::PostLocked).extend_err(|_, _| {});
        }
        let forum_record: Option<DBForum> = state
            .db
            .select(("forum", post_record.forum.key.clone()))
            .await
            .map_err(RtwalkError::from)
            .extend_err(|_, _| {})?;
        if let Some(forum_record) = forum_record {
            if forum_record.locked && !user.admin {
                return Err(RtwalkError::ForumLocked).extend_err(|_, _| {});
            }
        }

        let mut upload_values = Vec::with_capacity(attachments.len());
        for v in attachments {
            let upload_value = v.value(&ctx)?;
            if upload_value.size()? > config::MAX_UPLOAD_SIZE {
                return Err(RtwalkError::MaxUploadSizeExceeded).extend_err(|_, _| {});
            }
            upload_values.push(upload_value);
        }

        let mut uploads: Vec<File> = Vec::with_capacity(upload_values.len());
        for mut upload_value in upload_values {
            let f = File::for_owner(&user.id, &upload_value.filename);
            if let Err(e) = f.save(&state.op, &mut upload_value).await {
                for saved in &uploads {
                    let _ = saved.delete(&state.op).await;
                }
                return Err(e).extend_err(|_, _| {});
            }
            uploads.push(f);
        }

        let comment: Comment =
            match comments::create_comment(&state, content, uploads.clone(), user.id, post).await {
                Ok(comment) => comment.into(),
                Err(e) => {
                    for saved in &uploads {
                        let _ = saved.delete(&state.op).await;
                    }
                    return Err(e).extend_err(|_, _| {});
                }
            };

        state
            .redis
            .publish(
                crate::rte::CHANNEL_COMMENT_CREATE,
                serde_json::to_vec(&RtEvent {
                    ty: RtEventType::CommentCreate,
                    event_data: RtEventData::CommentCreate(CommentCreateEvent {
                        data: comment.clone(),
                    }),
                })
                .expect("Cant fail to serialize self constructed data"),
            )
            .await
            .map_err(RtwalkError::from)
            .extend_err(|_, _| {})?;

        Ok(comment)
    }

    #[graphql(guard = Role::Authenticated)]
    async fn update_comment<'r>(
        &self,
        ctx: &Context<'r>,
        comment_id: Key,
        #[graphql(validator(min_length = 1, max_length = 1_000))] content: MaybeUndefined<String>,
        remove_attachments: bool,
    ) -> async_graphql::Result<Comment> {
        let state = state!(ctx);
        let user = user!(ctx);

        let comment: Option<DBComment> = state
            .db
            .select(("comment", comment_id.0))
            .await
            .map_err(RtwalkError::from)
            .extend_err(|_, _| {})?;

        if let Some(mut comment) = comment {
            let original_comment: Comment = comment.clone().into();

            if user.id.0 != comment.commenter.key {
                return Err(RtwalkError::UnauhorizedRequest).extend_err(|_, _| {});
            }

            if !user.admin {
                let parent_post: Option<DBPost> = state
                    .db
                    .select(("post", comment.post.key.clone()))
                    .await
                    .map_err(RtwalkError::from)
                    .extend_err(|_, _| {})?;
                if let Some(parent_post) = parent_post {
                    if parent_post.locked {
                        return Err(RtwalkError::PostLocked).extend_err(|_, _| {});
                    }
                    let parent_forum: Option<DBForum> = state
                        .db
                        .select(("forum", parent_post.forum.key.clone()))
                        .await
                        .map_err(RtwalkError::from)
                        .extend_err(|_, _| {})?;
                    if let Some(parent_forum) = parent_forum {
                        if parent_forum.locked {
                            return Err(RtwalkError::ForumLocked).extend_err(|_, _| {});
                        }
                    }
                }
            }

            if content.is_null() {
                comment.content = None;
            } else if let MaybeUndefined::Value(content) = content {
                comment.content = Some(content);
            }

            if remove_attachments {
                for attachment in &comment.attachments {
                    attachment.delete(&state.op).await.extend_err(|_, _| {})?;
                }
                comment.attachments.clear();
            }

            comment.edited_at = Utc::now();

            let res: Option<DBComment> = state
                .db
                .update(&comment.id)
                .content(comment)
                .await
                .map_err(RtwalkError::from)
                .extend_err(|_, _| {})?;

            let updated_comment: Comment = res.expect("Comment exists").into();

            state
                .redis
                .publish(
                    crate::rte::CHANNEL_COMMENT_UPDATE,
                    serde_json::to_vec(&RtEvent {
                        ty: RtEventType::CommentEdit,
                        event_data: RtEventData::CommentEdit(CommentEditEvent {
                            original: original_comment,
                            new: updated_comment.clone(),
                        }),
                    })
                    .expect("Cant fail to serialize self constructed data"),
                )
                .await
            .map_err(RtwalkError::from)
            .extend_err(|_, _| {})?;

            Ok(updated_comment)
        } else {
            Err(RtwalkError::CommentNotFound).extend_err(|_, _| {})
        }
    }
}

// TODO: Add more useful criterias
#[derive(OneofObject)]
pub enum MultipleCommentSelectCriteria {
    Post(Key),
    Search(String),
}
