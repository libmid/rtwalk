use async_graphql::{SimpleObject, UploadValue};
use opendal::Operator;
use serde::{Deserialize, Serialize};
use std::io::Read;
use surrealdb::types::SurrealValue;

use super::Key;
use crate::{config, error::RtwalkError};

pub fn sanitize_filename(filename: &str) -> String {
    let base = filename
        .split(['/', '\\'])
        .rfind(|segment| !segment.is_empty())
        .unwrap_or("");
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_start_matches('.');
    let truncated: String = trimmed.chars().take(128).collect();
    if truncated.is_empty() {
        "file".to_string()
    } else {
        truncated
    }
}

#[derive(SimpleObject, Serialize, Deserialize, Debug, Clone, SurrealValue)]
pub struct File {
    pub loc: String,
}

impl File {
    pub fn for_owner(owner_id: &Key, filename: &str) -> Self {
        Self {
            loc: format!(
                "{}/{}-{}",
                owner_id.to_string(),
                cuid2::cuid(),
                sanitize_filename(filename)
            ),
        }
    }

    pub fn validate_loc(loc: &str) -> Result<(&str, &str), RtwalkError> {
        if loc.contains('\\') || loc.contains('\0') {
            return Err(RtwalkError::InvalidFilePath);
        }
        let mut parts = loc.split('/');
        let dir = parts.next().ok_or(RtwalkError::InvalidFilePath)?;
        let filename = parts.next().ok_or(RtwalkError::InvalidFilePath)?;
        if parts.next().is_some() {
            return Err(RtwalkError::InvalidFilePath);
        }
        if dir.is_empty()
            || dir == "."
            || dir == ".."
            || !dir
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return Err(RtwalkError::InvalidFilePath);
        }
        if filename.is_empty()
            || filename == "."
            || filename == ".."
            || filename.starts_with('.')
        {
            return Err(RtwalkError::InvalidFilePath);
        }
        Ok((dir, filename))
    }
}

pub trait FileOps {
    async fn save(&self, op: &Operator, file: &mut UploadValue) -> Result<(), RtwalkError>;
    async fn delete(&self, op: &Operator) -> Result<(), RtwalkError>;
}

impl FileOps for File {
    async fn save(&self, op: &Operator, upload_value: &mut UploadValue) -> Result<(), RtwalkError> {
        let size = upload_value
            .size()
            .map_err(|e| RtwalkError::InternalError(e.into()))?;
        if size > config::MAX_UPLOAD_SIZE {
            return Err(RtwalkError::MaxUploadSizeExceeded);
        }

        let mut buffer = Vec::with_capacity(size as usize);
        (&mut upload_value.content)
            .take(config::MAX_UPLOAD_SIZE + 1)
            .read_to_end(&mut buffer)
            .map_err(|e| RtwalkError::InternalError(e.into()))?;

        if buffer.len() as u64 > config::MAX_UPLOAD_SIZE {
            return Err(RtwalkError::MaxUploadSizeExceeded);
        }

        op.write(&self.loc, buffer).await?;

        Ok(())
    }

    async fn delete(&self, op: &Operator) -> Result<(), RtwalkError> {
        op.delete(&self.loc).await?;

        Ok(())
    }
}

impl FileOps for Option<File> {
    async fn save(&self, op: &Operator, file: &mut UploadValue) -> Result<(), RtwalkError> {
        if let Some(f) = self {
            f.save(op, file).await?;
        }
        Ok(())
    }

    async fn delete(&self, op: &Operator) -> Result<(), RtwalkError> {
        if let Some(f) = self {
            f.delete(op).await?;
        }
        Ok(())
    }
}
