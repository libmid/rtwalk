use std::ops::Deref;

use crate::config;
use crate::models::user::User;
use crate::models::Key;
use crate::template::EmailVerify;
use crate::{
    error::RtwalkError,
    models::user::{DBUser, DBUserSecret},
    state::State,
};

use argon2::{
    password_hash::{rand_core::OsRng, PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
    Argon2,
};
use async_graphql::CustomValidator;
use chrono::{Duration, Utc};
use cuid2::cuid;
use lettre::message::header::ContentType;
use lettre::{AsyncTransport, Message};
use rand::Rng;

use rustis::commands::{GenericCommands, SetCommands};
use rustis::{
    client::BatchPreparedCommand,
    commands::{SetCondition, SetExpiration, StringCommands},
};
use rusty_paseto::prelude::*;
use sailfish::TemplateSimple;
use surrealdb::types::RecordId;
use tracing::warn;
use zxcvbn::zxcvbn;

use super::resolvers::users::{MultipleUserSelectCriteria, UserSelectCriteria};
use super::PageInfo;

pub struct PasswordValidator<'a>(pub &'a str, pub &'a str);

impl<'a> CustomValidator<String> for PasswordValidator<'a> {
    fn check(
        &self,
        value: &String,
    ) -> std::result::Result<(), async_graphql::InputValueError<String>> {
        let entropy = zxcvbn(value, &[self.0, self.1]);
        if std::convert::Into::<u8>::into(entropy.score()) < config::MIN_PASSWORD_SCORE {
            // NOTE: Same as above
            return Err(async_graphql::InputValueError::from(format!(
                "Password too weak [{}/{}]",
                entropy.score(),
                4
            ))
            .with_extension("tp", "WEAK_PASSWORD"));
        }
        Ok(())
    }
}

async fn send_email(
    state: &State,
    to_name: &str,
    to_email: &str,
    subject: &str,
    content_type: ContentType,
    body: String,
) -> Result<(), RtwalkError> {
    let Some(ref smtp) = state.smtp else {
        warn!("SMTP is disabled; skipping '{}' email", subject);
        return Ok(());
    };

    let from = format!("{} <{}>", smtp.from_name, smtp.from_email)
        .parse()
        .map_err(|e: lettre::address::AddressError| RtwalkError::InternalError(e.into()))?;
    let to = format!("{to_name} <{to_email}>")
        .parse()
        .map_err(|e: lettre::address::AddressError| RtwalkError::InternalError(e.into()))?;

    let email_message = Message::builder()
        .from(from)
        .to(to)
        .subject(subject)
        .header(content_type)
        .body(body)
        .map_err(|e| RtwalkError::InternalError(e.into()))?;

    smtp.mailer.send(email_message).await?;
    Ok(())
}

pub async fn push_pending(
    state: &State,
    username: String,
    email: String,
    password: String,
) -> Result<(), RtwalkError> {
    // Assumes data is already validated.
    // First make sure username is unique
    let mut exists = state
        .db
        .query("SELECT 1 FROM user WHERE username = $username; SELECT 1 FROM user_secret WHERE email = $email")
        // .query("SELECT 1 FROM user_secret WHERE email = $email")
        .bind(("username", username.clone()))
        .bind(("email", email.clone()))
        .await?;
    let username_exists: Option<u64> = exists.take((0, "1"))?;
    if username_exists.is_some() {
        return Err(RtwalkError::UsernameAlreadyExists);
    }
    // Make sure no one is trying to verify with the same suername
    let user: Option<String> = state.redis.get(format!("pending:{}", &username)).await?;
    if user.is_some() {
        return Err(RtwalkError::UsernameAlreadyExists);
    }

    // Check if user with same email already exists.
    let email_exists: Option<u64> = exists.take((1, "1"))?;
    if email_exists.is_some() {
        // Silently drop.
        return Ok(());
    }
    // Hash password
    let password_hash = tokio::task::spawn_blocking(move || {
        let salt = SaltString::generate(&mut OsRng);
        let argon2 = Argon2::default();
        argon2
            .hash_password(password.as_bytes(), &salt)
            .map_err(|e| RtwalkError::InternalError(e.into()))
            .map(|h| h.to_string())
    })
    .await
    .map_err(|e| RtwalkError::InternalError(e.into()))??;
    // We have verified and confirmed user is valid, generate verification code.
    let code = rand::thread_rng().gen_range(10000..=99999);

    let template = EmailVerify {
        username: &username,
        code,
        site_name: &state.site_name,
    }
    .render_once()
    .expect("Can't fail");

    send_email(
        state,
        &username,
        &email,
        "Verify your email",
        ContentType::TEXT_HTML,
        template,
    )
    .await?;
    // Construct user and secret.
    let (pending_user_key, tries_remaining_key, secret_key, verification_code_key) = (
        format!("pending:{}", &username),
        format!("remaining_tries:{}", &username),
        format!("pending_secret:{}", &username),
        format!("verification_code:{}", &username),
    );
    let user = DBUser::new(username.deref().into(), false, None);
    let secret = DBUserSecret {
        user: user.id.clone(),
        email: email.into(),
        password: password_hash.into(),
        banned: false,
    };
    // Push the state into redis with a ttl.
    let mut pipeline = state.redis.create_pipeline();
    pipeline
        .set_with_options(
            pending_user_key,
            serde_json::to_string(&user).map_err(|e| {
                RtwalkError::ImpossibleError("Serialization of DBUser can't fail", Some(e.into()))
            })?,
            SetCondition::NX,
            SetExpiration::Ex(config::VERIFICATION_CODE_EXPIERY_SECONDS),
            false,
        )
        .forget();
    pipeline
        .set_with_options(
            secret_key,
            serde_json::to_string(&secret).map_err(|e| {
                RtwalkError::ImpossibleError(
                    "Serialization of DBUserSecret can't fail",
                    Some(e.into()),
                )
            })?,
            SetCondition::NX,
            SetExpiration::Ex(config::VERIFICATION_CODE_EXPIERY_SECONDS),
            false,
        )
        .forget();
    pipeline
        .set_with_options(
            tries_remaining_key,
            4,
            SetCondition::NX,
            SetExpiration::Ex(config::VERIFICATION_CODE_EXPIERY_SECONDS),
            false,
        )
        .forget();
    pipeline
        .set_with_options(
            verification_code_key,
            code,
            SetCondition::NX,
            SetExpiration::Ex(config::VERIFICATION_CODE_EXPIERY_SECONDS),
            false,
        )
        .forget();
    pipeline.execute::<()>().await?;

    // We are done
    Ok(())
}

// TODO: There are a bunch of seperate string allocation for keys
// maybe do those at once?
pub async fn verify_user(
    state: &State,
    username: String,
    code: u64,
) -> Result<DBUser, RtwalkError> {
    let user: Option<String> = state.redis.get(format!("pending:{}", &username)).await?;
    if let Some(user) = user {
        let mut pipeline = state.redis.create_pipeline();
        pipeline
            .get::<_, Option<u64>>(format!("remaining_tries:{}", &username))
            .queue();
        pipeline
            .get::<_, Option<String>>(format!("pending_secret:{}", &username))
            .queue();
        pipeline
            .get::<_, Option<u64>>(format!("verification_code:{}", &username))
            .queue();

        let (remaining_tries, pending_secret, verification_code): (
            Option<u64>,
            Option<String>,
            Option<u64>,
        ) = pipeline.execute().await?;
        let (Some(remaining_tries), Some(pending_secret), Some(verification_code)) =
            (remaining_tries, pending_secret, verification_code)
        else {
            return Err(RtwalkError::VerificationCodeExpired);
        };

        if remaining_tries == 0 {
            let mut pipeline = state.redis.create_pipeline();
            pipeline.del(format!("pending:{}", &username)).forget();
            pipeline
                .del(format!("remaining_tries:{}", &username))
                .forget();
            pipeline
                .del(format!("pending_secret:{}", &username))
                .forget();
            pipeline
                .del(format!("verification_code:{}", &username))
                .forget();
            pipeline.execute::<()>().await?;
            return Err(RtwalkError::VerificationCodeExpired);
        }

        if code != verification_code {
            if remaining_tries <= 1 {
                let mut pipeline = state.redis.create_pipeline();
                pipeline.del(format!("pending:{}", &username)).forget();
                pipeline
                    .del(format!("remaining_tries:{}", &username))
                    .forget();
                pipeline
                    .del(format!("pending_secret:{}", &username))
                    .forget();
                pipeline
                    .del(format!("verification_code:{}", &username))
                    .forget();
                pipeline.execute::<()>().await?;
                return Err(RtwalkError::VerificationCodeExpired);
            }
            state
                .redis
                .decr(format!("remaining_tries:{}", &username))
                .await?;
            return Err(RtwalkError::InvalidVerificationCode);
        }
        // The user is REAL, make his account
        let user = create_user(
            state,
            serde_json::from_str(&user).map_err(|e| {
                RtwalkError::ImpossibleError(
                    "User serialized by server can't be invalid",
                    Some(e.into()),
                )
            })?,
            serde_json::from_str(&pending_secret).map_err(|e| {
                RtwalkError::ImpossibleError(
                    "UserSecret serialized by server can't be invalid",
                    Some(e.into()),
                )
            })?,
        )
        .await?;
        // Delete keys.
        let mut pipeline = state.redis.create_pipeline();
        pipeline.del(format!("pending:{}", &username)).forget();
        pipeline
            .del(format!("remaining_tries:{}", &username))
            .forget();
        pipeline
            .del(format!("pending_secret:{}", &username))
            .forget();
        pipeline
            .del(format!("verification_code:{}", &username))
            .forget();
        pipeline.execute::<()>().await?;
        // We are done
        return Ok(user);
    }
    Err(RtwalkError::VerificationCodeExpired)
}

async fn create_user(
    state: &State,
    user: DBUser,
    secret: DBUserSecret,
) -> Result<DBUser, RtwalkError> {
    state
        .db
        .query("BEGIN TRANSACTION; CREATE user CONTENT $user; CREATE user_secret CONTENT $secret; COMMIT TRANSACTION")
        // .query("CREATE user CONTENT $user")
        // .query("CREATE user_secret CONTENT $secret")
        // .query("COMMIT TRANSACTION")
        .bind(("user", user.clone()))
        .bind(("secret", secret))
        .await?;
    Ok(user)
}

pub async fn create_bot(
    state: &State,
    owner_id: Key,
    username: String,
) -> Result<(String, DBUser), RtwalkError> {
    let mut exists = state
        .db
        .query("SELECT 1 FROM user WHERE username = $username")
        .bind(("username", username.clone()))
        .await?;
    let username_exists: Option<u64> = exists.take((0, "1"))?;
    if username_exists.is_some() {
        return Err(RtwalkError::UsernameAlreadyExists);
    }
    // Make sure no one is trying to verify with the same suername
    let user: Option<String> = state.redis.get(format!("pending:{}", &username)).await?;
    if user.is_some() {
        return Err(RtwalkError::UsernameAlreadyExists);
    }

    let email = cuid();
    let password = cuid();

    let creds = format!("{}@{}", &email, &password);

    let password_hash = tokio::task::spawn_blocking(move || {
        let salt = SaltString::generate(&mut OsRng);
        let argon2 = Argon2::default();
        argon2
            .hash_password(password.as_bytes(), &salt)
            .map(|p| p.to_string())
            .map_err(|e| RtwalkError::InternalError(e.into()))
    })
    .await
    .map_err(|e| RtwalkError::InternalError(e.into()))??;

    let bot = DBUser::new(
        username.into(),
        true,
        Some(RecordId::new("user", owner_id.0)),
    );
    let secret = DBUserSecret {
        user: bot.id.clone(),
        email: email.into(),
        password: password_hash.into(),
        banned: false,
    };

    let bot = create_user(state, bot, secret).await?;

    Ok((creds, bot))
}

// Returns the user if creds are correct, else return error
pub async fn login_user(
    state: &State,
    email: String,
    password: String,
) -> Result<DBUser, RtwalkError> {
    // First try to find user and their secret
    let mut res = state
        .db
        .query("SELECT password, banned, user.* AS user FROM user_secret WHERE email = $email")
        .bind(("email", email.clone()))
        .await?;
    let password_hash: Option<String> = res.take((0, "password"))?;
    if let Some(password_hash) = password_hash {
        if tokio::task::spawn_blocking(move || {
            PasswordHash::new(&password_hash)
                .map_err(|e| {
                    RtwalkError::ImpossibleError(
                        "Hash created by server can't be invalid",
                        Some(e.into()),
                    )
                })
                .map(|h| {
                    Argon2::default()
                        .verify_password(password.as_bytes(), &h)
                        .is_ok()
                })
        })
        .await
        .map_err(|e| RtwalkError::InternalError(e.into()))??
        {
            let banned: Option<bool> = res.take((0, "banned"))?;
            if banned.unwrap_or(false) {
                return Err(RtwalkError::BannedUser);
            }

            let user: Option<DBUser> = res.take((0, "user"))?;
            return Ok(user.ok_or(RtwalkError::ImpossibleError(
                "Secret exists but user doesnt",
                None,
            ))?);
        }
    }

    return Err(RtwalkError::InvalidCredentials);
}

pub async fn verify_bot_belongs_to_user(
    state: &State,
    user_id: &Key,
    bot_id: &Key,
) -> Result<DBUser, RtwalkError> {
    let mut bot = state
        .db
        .query("SELECT * FROM user WHERE id = $id")
        .bind(("id", RecordId::new("user", bot_id.0.clone())))
        .await?;
    let bot: Option<DBUser> = bot.take(0)?;

    if let Some(bot) = bot {
        if let Some(ref owner) = bot.owner {
            if owner.key == user_id.0 {
                return Ok(bot);
            }
        }
    }
    Err(RtwalkError::UnauhorizedRequest)
}

pub async fn reset_bot_password(state: &State, bot_id: &Key) -> Result<String, RtwalkError> {
    let password = cuid();

    let creds = format!("@{}", &password);

    let password_hash = tokio::task::spawn_blocking(move || {
        let salt = SaltString::generate(&mut OsRng);
        let argon2 = Argon2::default();
        argon2
            .hash_password(password.as_bytes(), &salt)
            .map(|p| p.to_string())
            .map_err(|e| RtwalkError::InternalError(e.into()))
    })
    .await
    .map_err(|e| RtwalkError::InternalError(e.into()))??;

    let mut res = state
        .db
        .query("UPDATE user_secret SET password = $password_hash WHERE user = $user RETURN email")
        .bind(("password_hash", password_hash))
        .bind(("user", RecordId::new("user", bot_id.0.clone())))
        .await?;

    let mut email =
        res.take::<Option<String>>((0, "email"))?
            .ok_or(RtwalkError::ImpossibleError(
                "Email exists if secret exists",
                None,
            ))?;
    email.push_str(&creds);

    Ok(email)
}

pub async fn reset_password(state: &State, email: &str) -> Result<(), RtwalkError> {
    let mut res = state
        .db
        .query("SELECT password, user.bot as bot FROM user_secret WHERE email = $email")
        .bind(("email", email.to_string()))
        .await?;
    let password_hash: Option<String> = res.take((0, "password"))?;
    let bot: Option<bool> = res.take((0, "bot"))?;
    if let Some(password_hash) = password_hash {
        if bot.unwrap_or(false) {
            return Err(RtwalkError::UnauthenticatedRequest);
        }
        let expires_at = (Utc::now() + Duration::minutes(15)).to_rfc3339();
        let token = PasetoBuilder::<V4, Local>::default()
            .set_claim(
                ExpirationClaim::try_from(expires_at.as_str())
                    .map_err(|e| RtwalkError::InternalError(e.into()))?,
            )
            .set_claim(
                CustomClaim::try_from(("password_hash", password_hash)).map_err(|_| {
                    RtwalkError::ImpossibleError("Claim from (&str, &str) will be successful", None)
                })?,
            )
            .set_claim(CustomClaim::try_from(("email", email)).map_err(|_| {
                RtwalkError::ImpossibleError("Claim from (&str, &str) will be successful", None)
            })?)
            .build(&state.paseto_key)
            .map_err(|e| RtwalkError::InternalError(e.into()))?;
        send_email(
            state,
            email,
            email,
            "Reset your password",
            ContentType::TEXT_PLAIN,
            format!("Use this token to reset your password:\n\n{token}"),
        )
        .await?;
    }
    Ok(())
}

pub async fn set_new_password(
    state: &State,
    token: &str,
    new_password: String,
) -> Result<(), RtwalkError> {
    let data = PasetoParser::<V4, Local>::default()
        .parse(&token, &state.paseto_key)
        .map_err(|_| RtwalkError::InvalidPasswordResetToken)?;

    let password_hash = data["password_hash"]
        .as_str()
        .ok_or(RtwalkError::InvalidPasswordResetToken)?
        .to_string();
    let email = data["email"]
        .as_str()
        .ok_or(RtwalkError::InvalidPasswordResetToken)?
        .to_string();
    let mut res = state
        .db
        .query("SELECT user FROM user_secret WHERE password = $password_hash AND email = $email")
        .bind(("password_hash", password_hash))
        .bind(("email", email.clone()))
        .await?;
    let user_id: Option<RecordId> = res.take((0, "user"))?;
    if let Some(user_id) = user_id {
        let new_password_hash = tokio::task::spawn_blocking(move || {
            let salt = SaltString::generate(&mut OsRng);
            let argon2 = Argon2::default();
            argon2
                .hash_password(new_password.as_bytes(), &salt)
                .map(|p| p.to_string())
                .map_err(|e| RtwalkError::InternalError(e.into()))
        })
        .await
        .map_err(|e| RtwalkError::InternalError(e.into()))??;

        state
            .db
            .query("UPDATE user_secret SET password = $new_password_hash WHERE email = $email")
            .bind(("new_password_hash", new_password_hash))
            .bind(("email", email))
            .await?;

        let user_key = Key(user_id.key).to_string();
        let tracker_key = format!("auth_session_tracker:{user_key}");
        let sessions: Vec<String> = state.redis.smembers(&tracker_key).await?;
        let mut pipeline = state.redis.create_pipeline();
        for session in sessions {
            pipeline.del(format!("auth_session:{session}")).forget();
        }
        pipeline.del(tracker_key).forget();
        pipeline.execute::<()>().await?;

        return Ok(());
    }
    Err(RtwalkError::InvalidPasswordResetToken)
}

pub async fn update_user(state: &State, updated_user: User) -> Result<DBUser, RtwalkError> {
    let mut db_user: DBUser = updated_user.into();
    db_user.modified_at = Utc::now();

    let mut exists = state
        .db
        .query("SELECT 1 FROM user WHERE username = $username AND id != $id")
        .bind(("username", db_user.username.clone()))
        .bind(("id", db_user.id.clone()))
        .await?;
    let username_exists: Option<u64> = exists.take((0, "1"))?;
    if username_exists.is_some() {
        return Err(RtwalkError::UsernameAlreadyExists);
    }

    let res: Option<DBUser> = state.db.update(&db_user.id).content(db_user).await?;

    res.ok_or(RtwalkError::ImpossibleError("Failed at user update", None))
}

pub async fn fetch_user(
    state: &State,
    criteria: UserSelectCriteria,
) -> Result<Option<DBUser>, RtwalkError> {
    let user: Option<DBUser> = match criteria {
        UserSelectCriteria::Id(id) => state.db.select(("user", id)).await?,
        UserSelectCriteria::Username(username) => {
            let mut res = state
                .db
                .query("SELECT * FROM user WHERE username = $username")
                .bind(("username", username))
                .await?;

            res.take(0)?
        }
    };

    Ok(user)
}

pub async fn fetch_users(
    state: &State,
    criteria: MultipleUserSelectCriteria,
    page_info: &PageInfo,
) -> Result<Vec<DBUser>, RtwalkError> {
    let mut queries = vec![];
    let user: Vec<DBUser> = match criteria {
        MultipleUserSelectCriteria::Ids(ids) => {
            queries.clear();
            queries.push("SELECT * FROM $ids LIMIT $limit START $start");

            if page_info.needs_page_info {
                queries.push("SELECT count() as total FROM $ids GROUP ALL");
            }

            let query = state.db.query(queries.join(";"));
            let mut res = query
                .bind((
                    "ids",
                    ids.into_iter()
                        .map(|x| RecordId::new("user", x))
                        .collect::<Vec<_>>(),
                ))
                .bind(("limit", page_info.per_page))
                .bind(("start", page_info.offset()))
                .await?;

            if page_info.needs_page_info {
                if let Some(total) = res.take((1, "total"))? {
                    page_info.set_total(total);
                }
            }

            res.take(0)?
        }
        MultipleUserSelectCriteria::Usernames(usernames) => {
            queries.clear();
            queries
                .push("SELECT * FROM user WHERE username IN $usernames LIMIT $limit START $start");

            if page_info.needs_page_info {
                queries.push("SELECT count() as total FROM user WHERE username IN $usernames GROUP ALL");
            }

            let query = state.db.query(queries.join(";"));
            let mut res = query
                .bind(("usernames", usernames))
                .bind(("limit", page_info.per_page))
                .bind(("start", page_info.offset()))
                .await?;

            if page_info.needs_page_info {
                if let Some(total) = res.take((1, "total"))? {
                    page_info.set_total(total);
                }
            }
            res.take(0)?
        }
        MultipleUserSelectCriteria::Search(search) => {
            queries.clear();
            queries.push("SELECT * FROM user WHERE username @0@ $query OR display_name @1@ $query OR bio @2@ $query ORDER BY created_at ASC LIMIT $limit START $start");
            if page_info.needs_page_info {
                queries.push("SELECT count() as total FROM user WHERE username @0@ $query OR display_name @1@ $query OR bio @2@ $query GROUP ALL")
            }

            let query = state.db.query(queries.join(";"));
            let mut res = query
                .bind(("query", search))
                .bind(("limit", page_info.per_page))
                .bind(("start", page_info.offset()))
                .await?;

            if page_info.needs_page_info {
                if let Some(total) = res.take((1, "total"))? {
                    page_info.set_total(total);
                }
            }

            res.take(0)?
        }
    };

    Ok(user)
}
