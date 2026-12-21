//! A value read once and kept, unless reading it failed: the next caller then tries again.
use crate::sync::Locked;
use std::future::Future;
use std::sync::Mutex;

use anyhow::Result;

/// Callers at the same time share one read. [`Kept::forget`] makes the next one read again.
pub struct Kept<T> {
    value: Mutex<Option<T>>,
    reading: tokio::sync::Mutex<()>,
}

impl<T> Default for Kept<T> {
    fn default() -> Self {
        Self {
            value: Mutex::new(None),
            reading: tokio::sync::Mutex::new(()),
        }
    }
}

impl<T: Clone> Kept<T> {
    pub fn now(&self) -> Option<T> {
        self.value.locked().clone()
    }

    pub fn set(&self, v: T) {
        *self.value.locked() = Some(v);
    }

    pub fn forget(&self) {
        *self.value.locked() = None;
    }

    /// The kept value, else `read`'s, kept only when it succeeds.
    pub async fn get<F>(&self, read: F) -> Result<T>
    where
        F: Future<Output = Result<T>>,
    {
        if let Some(v) = self.now() {
            return Ok(v);
        }
        let _one = self.reading.lock().await;
        if let Some(v) = self.now() {
            return Ok(v);
        }
        let v = read.await?;
        self.set(v.clone());
        Ok(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_failed_read_is_tried_again() {
        let k = Kept::<u8>::default();
        assert!(k.get(async { anyhow::bail!("down") }).await.is_err());
        assert_eq!(k.get(async { Ok(1) }).await.unwrap(), 1);
        assert_eq!(k.get(async { Ok(2) }).await.unwrap(), 1, "kept");
        k.forget();
        assert_eq!(k.get(async { Ok(3) }).await.unwrap(), 3);
    }
}
