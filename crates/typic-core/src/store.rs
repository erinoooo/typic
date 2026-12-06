//! Persistence boundary. The runtime depends only on this trait; concrete storage
//! lives with the embedding application.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard};

use crate::ids::is_valid_session_id;
use crate::message::Message;
use crate::session::{Session, SessionMeta};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StoreError {
    #[error("session `{0}` not found")]
    NotFound(String),
    #[error("session `{0}` already exists")]
    AlreadyExists(String),
    #[error("invalid session id `{0}`")]
    InvalidId(String),
    #[error("storage error: {0}")]
    Storage(String),
}

pub trait SessionStore: Send + Sync {
    fn create(&self, meta: &SessionMeta) -> Result<(), StoreError>;
    fn load(&self, id: &str) -> Result<Session, StoreError>;
    /// Metadata for every session, newest first. Must not require loading histories.
    fn list(&self) -> Result<Vec<SessionMeta>, StoreError>;
    /// Appends one message to a session's history.
    fn append(&self, id: &str, message: &Message) -> Result<(), StoreError>;
    fn delete(&self, id: &str) -> Result<(), StoreError>;
    /// Gives a session a title. Stores that cannot keep titles leave it unchanged.
    fn set_title(&self, _id: &str, _title: &str) -> Result<(), StoreError> {
        Ok(())
    }
    /// Replaces a session's metadata header. Stores that cannot update metadata leave it
    /// unchanged; the turn continues with the in-memory value.
    fn update_meta(&self, _meta: &SessionMeta) -> Result<(), StoreError> {
        Ok(())
    }
    /// Keeps only the first `len` messages. Stores that cannot truncate leave history intact.
    fn truncate(&self, _id: &str, _len: usize) -> Result<(), StoreError> {
        Ok(())
    }
}

/// A volatile store, useful for tests and ephemeral deployments.
#[derive(Default)]
pub struct MemoryStore {
    sessions: Mutex<BTreeMap<String, Session>>,
}

impl MemoryStore {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<String, Session>> {
        self.sessions.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl SessionStore for MemoryStore {
    fn create(&self, meta: &SessionMeta) -> Result<(), StoreError> {
        if !is_valid_session_id(&meta.id) {
            return Err(StoreError::InvalidId(meta.id.clone()));
        }
        let mut sessions = self.lock();
        if sessions.contains_key(&meta.id) {
            return Err(StoreError::AlreadyExists(meta.id.clone()));
        }
        sessions.insert(meta.id.clone(), Session::new(meta.clone()));
        Ok(())
    }

    fn load(&self, id: &str) -> Result<Session, StoreError> {
        self.lock()
            .get(id)
            .cloned()
            .ok_or_else(|| StoreError::NotFound(id.to_owned()))
    }

    fn list(&self) -> Result<Vec<SessionMeta>, StoreError> {
        let mut metas: Vec<SessionMeta> = self.lock().values().map(|s| s.meta.clone()).collect();
        metas.sort_by_key(|m| std::cmp::Reverse(m.created_ms));
        Ok(metas)
    }

    fn append(&self, id: &str, message: &Message) -> Result<(), StoreError> {
        let mut sessions = self.lock();
        let session = sessions
            .get_mut(id)
            .ok_or_else(|| StoreError::NotFound(id.to_owned()))?;
        session.messages.push(message.clone());
        Ok(())
    }

    fn delete(&self, id: &str) -> Result<(), StoreError> {
        self.lock()
            .remove(id)
            .map(|_| ())
            .ok_or_else(|| StoreError::NotFound(id.to_owned()))
    }

    fn update_meta(&self, meta: &SessionMeta) -> Result<(), StoreError> {
        let mut sessions = self.lock();
        let session = sessions
            .get_mut(&meta.id)
            .ok_or_else(|| StoreError::NotFound(meta.id.clone()))?;
        session.meta = meta.clone();
        Ok(())
    }

    fn truncate(&self, id: &str, len: usize) -> Result<(), StoreError> {
        let mut sessions = self.lock();
        let session = sessions
            .get_mut(id)
            .ok_or_else(|| StoreError::NotFound(id.to_owned()))?;
        session.messages.truncate(len);
        Ok(())
    }
}
