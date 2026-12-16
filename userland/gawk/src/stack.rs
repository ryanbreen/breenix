//! Each awk function is an independently polled continuation. Only the
//! active one owns the VM borrow. Pending always means "enter this body",
//! never I/O. Polling and dropping a caller never walks its callees.
use super::*;
use std::{
    cell::Cell,
    future::{poll_fn, Future},
    ops::{Deref, DerefMut},
    task::{Context, Poll, Waker},
};

pub(super) struct Stack<'a> {
    pub(super) program: &'a Program,
    enter: Cell<Option<(&'a mut Vm, &'a [Stmt])>>,
    leave: Cell<Option<(&'a mut Vm, Res<()>)>>,
    bytes: Cell<usize>,
}

pub(super) struct Evaluator<'a> {
    pub(super) stack: &'a Stack<'a>,
    vm: Option<&'a mut Vm>,
}

impl Deref for Evaluator<'_> {
    type Target = Vm;
    fn deref(&self) -> &Vm {
        self.vm.as_deref().unwrap()
    }
}
impl DerefMut for Evaluator<'_> {
    fn deref_mut(&mut self) -> &mut Vm {
        self.vm.as_deref_mut().unwrap()
    }
}

// Limit interpreter continuation storage independently of the native
// stack. A simple call and one suspended inside a complex expression pay
// for different amounts of live state.
pub(super) fn boxed<'a, T>(
    stack: &'a Stack<'_>,
    f: impl Future<Output = Res<T>> + 'a,
) -> impl Future<Output = Res<T>> + 'a {
    let bytes = &stack.bytes;
    let used = bytes.get();
    let next = used + std::mem::size_of_val(&f);
    let f = Box::pin(f);
    async move {
        if next > BUDGET {
            return Err("function call stack memory exhausted".into());
        }
        bytes.set(next);
        let result = f.await;
        bytes.set(used);
        result
    }
}

const BUDGET: usize = 512 << 20;

impl<'a> Evaluator<'a> {
    pub(super) async fn suspend(&mut self, body: &'a [Stmt]) -> Res<()> {
        // A growing string argument can exhaust memory well before the
        // continuations themselves. Charge owned scalar buffers on entry.
        let used = self.stack.bytes.get();
        let mut next = used;
        for (name, value) in self.frames.last().unwrap() {
            next += name.capacity() + std::mem::size_of::<(String, Value)>();
            next += match value {
                Str(s) | Input(s) => s.capacity(),
                Big(s) => s.capacity(),
                _ => 0,
            };
        }
        if next > BUDGET {
            return Err("function call stack memory exhausted".into());
        }
        self.stack.bytes.set(next);
        self.stack.enter.set(Some((self.vm.take().unwrap(), body)));
        let (vm, result) = poll_fn(|_| match self.stack.leave.take() {
            None => Poll::Pending,
            Some(reply) => Poll::Ready(reply),
        })
        .await;
        self.vm = Some(vm);
        self.stack.bytes.set(used);
        result
    }
}

impl Vm {
    pub(super) fn execute(&mut self) -> Res<()> {
        let program = self.program.clone();
        let stack = Stack {
            program: &program,
            enter: Cell::new(None),
            leave: Cell::new(None),
            bytes: Cell::new(0),
        };
        let frame = |vm, body| {
            let stack = &stack;
            Box::pin(async move {
                let mut eval = Evaluator {
                    stack,
                    vm: Some(vm),
                };
                let result = match body {
                    Some(b) => eval.block(b).await,
                    None => eval.run_rules().await,
                };
                (eval.vm.unwrap(), result)
            })
        };
        let mut cx = Context::from_waker(Waker::noop());
        let mut frames = vec![frame(self, None)];
        loop {
            match frames.last_mut().unwrap().as_mut().poll(&mut cx) {
                Poll::Pending => {
                    let (vm, body) = stack.enter.take().unwrap();
                    frames.push(frame(vm, Some(body)));
                }
                Poll::Ready((vm, result)) => {
                    frames.pop();
                    if frames.is_empty() {
                        return result;
                    }
                    stack.leave.set(Some((vm, result)));
                }
            }
        }
    }
}
