//! One backend type for every database, for a choice made at run time.
use crate::{Backend, Entity, Error, Key, Repository, Result};
use std::{
    any::{Any, TypeId},
    future::Future,
    pin::Pin,
    sync::Arc,
};

type Pending<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

trait Erased<T>: Send + Sync {
    fn read<'a>(&'a self, key: &'a Key) -> Pending<'a, Option<(T, DynVersion)>>;
    fn write<'a>(
        &'a self,
        key: &'a Key,
        value: &'a T,
        expected: Option<&'a DynVersion>,
    ) -> Pending<'a, DynVersion>;
    fn remove<'a>(&'a self, key: &'a Key, expected: &'a DynVersion) -> Pending<'a, ()>;
    fn as_any(&self) -> &dyn Any;
}

/// The version token of whichever adapter made it.
pub struct DynVersion {
    token: Box<dyn Any + Send + Sync>,
    /// Several adapters use a `String`, so the type of the token does not tell them apart.
    adapter: TypeId,
}
impl DynVersion {
    fn new<B: 'static>(token: impl Any + Send + Sync) -> Self {
        Self {
            token: Box::new(token),
            adapter: TypeId::of::<B>(),
        }
    }
    fn of<B: 'static, V: 'static>(&self) -> Result<&V> {
        let token = self.token.downcast_ref();
        token
            .filter(|_| self.adapter == TypeId::of::<B>())
            .ok_or(Error::ForeignSnapshot)
    }
}

impl<T: Entity + 'static, B: Backend<T> + 'static> Erased<T> for B {
    fn read<'a>(&'a self, key: &'a Key) -> Pending<'a, Option<(T, DynVersion)>> {
        Box::pin(async move {
            let row = Backend::read(self, key).await?;
            Ok(row.map(|(value, version)| (value, DynVersion::new::<B>(version))))
        })
    }
    fn write<'a>(
        &'a self,
        key: &'a Key,
        value: &'a T,
        expected: Option<&'a DynVersion>,
    ) -> Pending<'a, DynVersion> {
        Box::pin(async move {
            let expected = expected.map(DynVersion::of::<B, _>).transpose()?;
            let version = Backend::write(self, key, value, expected).await?;
            Ok(DynVersion::new::<B>(version))
        })
    }
    fn remove<'a>(&'a self, key: &'a Key, expected: &'a DynVersion) -> Pending<'a, ()> {
        Box::pin(async move { Backend::<T>::remove(self, key, expected.of::<B, _>()?).await })
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Any `Backend<T>`, including one from another crate, behind one type. Cloning is cheap.
///
/// A snapshot from another adapter is refused with [`Error::ForeignSnapshot`].
pub struct DynBackend<T>(Arc<dyn Erased<T>>);
impl<T> Clone for DynBackend<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}
impl<T: Entity + 'static> DynBackend<T> {
    pub fn new(backend: impl Backend<T> + 'static) -> Self {
        Self(Arc::new(backend))
    }
    /// The concrete adapter, for what only one database offers, such as `Dynamo::query_index`.
    pub fn downcast_ref<B: 'static>(&self) -> Option<&B> {
        self.0.as_any().downcast_ref()
    }
}
impl<T: Entity> Backend<T> for DynBackend<T> {
    type Version = DynVersion;
    async fn read(&self, key: &Key) -> Result<Option<(T, DynVersion)>> {
        self.0.read(key).await
    }
    async fn write(
        &self,
        key: &Key,
        value: &T,
        expected: Option<&DynVersion>,
    ) -> Result<DynVersion> {
        self.0.write(key, value, expected).await
    }
    async fn remove(&self, key: &Key, expected: &DynVersion) -> Result<()> {
        self.0.remove(key, expected).await
    }
}

/// See [`crate::Database::repository_dyn`].
pub type DynRepository<T> = Repository<T, DynBackend<T>>;
