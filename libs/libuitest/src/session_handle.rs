//! An owned live pointer tears down its session on each exit path.

pub(super) trait Teardown {
    fn teardown_session(&mut self);
}

pub(super) enum SessionHandle<'a, S: Teardown> {
    Borrowed(&'a mut S),
    Owned(S),
}
impl<S: Teardown> core::ops::Deref for SessionHandle<'_, S> {
    type Target = S;
    fn deref(&self) -> &S {
        match self {
            Self::Borrowed(s) => s,
            Self::Owned(s) => s,
        }
    }
}
impl<S: Teardown> core::ops::DerefMut for SessionHandle<'_, S> {
    fn deref_mut(&mut self) -> &mut S {
        match self {
            Self::Borrowed(s) => s,
            Self::Owned(s) => s,
        }
    }
}
impl<S: Teardown> Drop for SessionHandle<'_, S> {
    fn drop(&mut self) {
        if let Self::Owned(session) = self {
            session.teardown_session();
        }
    }
}
