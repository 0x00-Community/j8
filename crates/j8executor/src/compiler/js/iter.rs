//! Iteration: iterator records, `for-of`, `for await`, `for-in`.
//!
//! An iterator record is three consecutive registers: the iterator, its `next` method, and whether it is done.

use j8bytecode::{CatchPrediction, Constant, Op, Runtime};
use j8framework::Error;
use oxc_ast::ast::{Expression, ForInStatement, ForOfStatement, ForStatementLeft};
use oxc_span::GetSpan;

use super::{COMPLETION_THROW, Compiler, Control};
use crate::compiler::emit::{Label, Reg};
use crate::compiler::scope::{Decls, Disposes};

impl<'a> Compiler<'a, '_> {
    /// The iterator record of `value[Symbol.iterator]()`; `at` is the position of the expression that is iterated, or of the
    /// pattern that iterates.
    pub(super) fn iterate(&mut self, value: Reg, at: u32) -> Reg {
        let rec = self.temps(3);
        self.at(at);
        self.op(Op::GetIterator, rec, value, Reg(0));
        self.get_named(rec.offset(1), rec, "next");
        self.boolean(rec.offset(2), false);
        rec
    }

    /// `d = ` the next result of the record, which must be an object.
    fn step_result(&mut self, rec: Reg, d: Reg) {
        self.call_with(d, rec.offset(1), Some(rec), &[]);
        let mut ok = Label::default();
        self.branch_if(Op::JumpIfReceiver, d, &mut ok);
        self.runtime_with(Runtime::ThrowIteratorResultNotAnObject, &[d], d);
        self.bind(&mut ok);
    }

    /// `d = ` the next value, `undefined` once the iterator is done.
    pub(super) fn iterator_next(&mut self, rec: Reg, d: Reg) {
        let done = rec.offset(2);
        let mut finished = Label::default();
        let mut end = Label::default();
        self.branch_if(Op::JumpIfTrue, done, &mut finished);
        self.boolean(done, true);
        let r = self.temp();
        let t = self.temp();
        self.step_result(rec, r);
        self.get_named(t, r, "done");
        self.branch_if(Op::JumpIfTrue, t, &mut finished);
        self.get_named(d, r, "value");
        self.boolean(done, false);
        self.jump(&mut end);
        self.bind(&mut finished);
        self.undefined(d);
        self.bind(&mut end);
        self.release(r);
    }

    /// `d = ` an array of the remaining values.
    pub(super) fn iterator_rest(&mut self, rec: Reg, d: Reg) {
        let done = rec.offset(2);
        let arr = self.temp();
        let index = self.temp();
        let r = self.temp();
        let t = self.temp();
        self.e().wide(Op::NewArrayEmpty, arr, 0);
        self.int(index, 0);
        let mut end = Label::default();
        self.branch_if(Op::JumpIfTrue, done, &mut end);
        self.boolean(done, true);
        let header = self.e().loop_header();
        self.step_result(rec, r);
        self.get_named(t, r, "done");
        self.branch_if(Op::JumpIfTrue, t, &mut end);
        self.get_named(t, r, "value");
        self.op(Op::SetInArrayLiteral, t, arr, index);
        self.op_n(Op::AddImm, index, index, 1);
        self.e().branch_back(Op::JumpLoop, 0, 0, header);
        self.bind(&mut end);
        self.mov(d, arr);
        self.release(arr);
    }

    /// IteratorClose for a normal completion: calls `return` and checks its result.
    pub(super) fn iterator_close(&mut self, rec: Reg) {
        let done = rec.offset(2);
        let mut end = Label::default();
        self.branch_if(Op::JumpIfTrue, done, &mut end);
        self.boolean(done, true);
        let m = self.temp();
        self.get_named(m, rec, "return");
        self.branch_if(Op::JumpIfNullish, m, &mut end);
        self.call_with(m, m, Some(rec), &[]);
        self.branch_if(Op::JumpIfReceiver, m, &mut end);
        self.runtime_with(Runtime::ThrowIteratorResultNotAnObject, &[m], m);
        self.bind(&mut end);
        self.release(m);
    }

    /// IteratorClose for a throw completion: calls `return` and ignores whatever it does.
    pub(super) fn iterator_close_quiet(&mut self, rec: Reg) {
        let mut end = Label::default();
        self.branch_if(Op::JumpIfTrue, rec.offset(2), &mut end);
        let _ = self.try_catch(
            CatchPrediction::Caught,
            |c| {
                let mut skip = Label::default();
                let m = c.temp();
                c.get_named(m, rec, "return");
                c.branch_if(Op::JumpIfNullish, m, &mut skip);
                c.call_with(m, m, Some(rec), &[]);
                c.bind(&mut skip);
                c.release(m);
                Ok(())
            },
            |_, _| Ok(()),
        );
        self.bind(&mut end);
    }

    /// Runs `f`, closing the iterator when it throws or leaves with a break, continue or return.
    pub(super) fn close_iterator_on_abrupt(&mut self, iter: Reg, f: impl FnOnce(&mut Self) -> Result<(), Error>) -> Result<(), Error> {
        self.closing_on_throw(iter, |c| {
            // A return injected at a suspended yield also exits the destructuring pattern.
            c.frame().controls.push(Control::Iterator(iter));
            f(c)?;
            c.frame().controls.pop();
            Ok(())
        })
    }

    fn closing_on_throw(&mut self, iter: Reg, f: impl FnOnce(&mut Self) -> Result<(), Error>) -> Result<(), Error> {
        self.try_catch(CatchPrediction::Uncaught, f, |c, ex| {
            c.iterator_close_quiet(iter);
            c.op(Op::ReThrow, Reg(0), ex, Reg(0));
            Ok(())
        })
    }

    fn left_disposes(left: &ForStatementLeft<'_>) -> Option<Disposes> {
        match left {
            ForStatementLeft::VariableDeclaration(d) => Disposes::of_declaration(d),
            _ => None,
        }
    }

    /// What is iterated: the names the head declares cannot be used in it yet.
    fn for_right(&mut self, left: &'a ForStatementLeft<'a>, right: &'a Expression<'a>, d: Reg) -> Result<(), Error> {
        self.scoped(&Decls::for_head(left).unready(), |c| c.expr(right, d))
    }

    fn for_left(&mut self, left: &'a ForStatementLeft<'a>, v: Reg) -> Result<(), Error> {
        match left {
            ForStatementLeft::VariableDeclaration(d) => {
                let decl = d.declarations.first().ok_or_else(|| self.unsupported(d.span, "an empty declaration"))?;
                if let Some(how) = Disposes::of_declaration(d) {
                    self.add_disposable(v, how);
                }
                self.bind_pattern(&decl.id, v, true)
            }
            t => self.assign_target(t.as_assignment_target().ok_or_else(|| self.unsupported(t.span(), "for-in / for-of target"))?, v),
        }
    }

    pub(super) fn for_of(&mut self, f: &'a ForOfStatement<'a>) -> Result<(), Error> {
        if f.r#await {
            return self.for_await(f);
        }
        let label = self.take_label();
        let src = self.temp();
        self.for_right(&f.left, &f.right, src)?;
        let iter = self.iterate(src, f.right.span().start);
        self.frame().controls.push(Control::Iterator(iter));
        let v = self.temp();
        let header = self.e().loop_header();
        let mut exit = Label::default();
        self.branch_if(Op::JumpIfTrue, iter.offset(2), &mut exit);
        self.iterator_next(iter, v);
        self.branch_if(Op::JumpIfTrue, iter.offset(2), &mut exit);
        self.push_jump(label, true, true);
        self.closing_on_throw(iter, |c| {
            c.scoped(&Decls::for_head(&f.left), |c| {
                c.disposing(Self::left_disposes(&f.left), |c| {
                    c.for_left(&f.left, v)?;
                    c.statement(&f.body)
                })
            })
        })?;
        self.loop_back(header);
        self.pop_jump();
        self.iterator_close(iter);
        self.bind(&mut exit);
        self.frame().controls.pop();
        self.release(src);
        Ok(())
    }

    fn for_await(&mut self, f: &'a ForOfStatement<'a>) -> Result<(), Error> {
        let label = self.take_label();
        let src = self.temp();
        self.for_right(&f.left, &f.right, src)?;
        let rec = self.async_iterate(src, f.right.span().start);
        let done = rec.offset(2);
        let next_result = self.temp();
        self.boolean(done, false);
        let prediction = CatchPrediction::AsyncAwait;
        self.try_finally(
            prediction,
            |c| {
                let header = c.e().loop_header();
                let mut exit = Label::default();
                c.boolean(done, true);
                c.call_with(next_result, rec.offset(1), Some(rec), &[]);
                c.await_value(next_result, next_result);
                let mut ok = Label::default();
                c.branch_if(Op::JumpIfReceiver, next_result, &mut ok);
                c.runtime_with(Runtime::ThrowIteratorResultNotAnObject, &[next_result], next_result);
                c.bind(&mut ok);
                let t = c.temp();
                c.get_named(t, next_result, "done");
                c.branch_if(Op::JumpIfTrue, t, &mut exit);
                c.release(t);
                c.get_named(next_result, next_result, "value");
                c.boolean(done, false);
                c.push_jump(label, true, true);
                c.scoped(&Decls::for_head(&f.left), |c| {
                    c.disposing(Self::left_disposes(&f.left), |c| {
                        c.for_left(&f.left, next_result)?;
                        c.statement(&f.body)
                    })
                })?;
                c.loop_back(header);
                c.pop_jump();
                c.bind(&mut exit);
                Ok(())
            },
            |c, token| {
                c.finalize_iteration(rec, done, token, prediction);
                Ok(())
            },
        )?;
        self.release(src);
        Ok(())
    }

    /// The record of `src[Symbol.asyncIterator]()`, or of an async-from-sync wrapper of its sync iterator.
    pub(super) fn async_iterate(&mut self, src: Reg, at: u32) -> Reg {
        let rec = self.temps(3);
        let method = rec.offset(1);
        let mut sync = Label::default();
        let mut got = Label::default();
        let k = self.constant(Constant::AsyncIteratorSymbol);
        self.load_const(method, k);
        self.op(Op::GetKeyed, method, src, method);
        self.branch_if(Op::JumpIfNullish, method, &mut sync);
        self.call_with(rec, method, Some(src), &[]);
        self.branch_if(Op::JumpIfReceiver, rec, &mut got);
        self.runtime0(Runtime::ThrowSymbolAsyncIteratorInvalid);
        self.bind(&mut sync);
        self.at(at);
        self.op(Op::GetIterator, rec, src, Reg(0));
        self.runtime_with(Runtime::InlineCreateAsyncFromSyncIterator, &[rec], rec);
        self.bind(&mut got);
        self.get_named(method, rec, "next");
        rec
    }

    /// The finalizer of `for await`: closes the iterator unless it is done, keeping a throw completion's exception.
    fn finalize_iteration(&mut self, rec: Reg, done: Reg, token: Reg, prediction: CatchPrediction) {
        let mut is_done = Label::default();
        self.branch_if(Op::JumpIfTrue, done, &mut is_done);
        let mut closed = Label::default();
        let _ = self.try_catch(
            prediction,
            |c| {
                let m = c.temp();
                c.get_named(m, rec, "return");
                c.branch_if(Op::JumpIfNullish, m, &mut closed);
                c.call_with(m, m, Some(rec), &[]);
                c.await_value(m, m);
                c.branch_if(Op::JumpIfReceiver, m, &mut closed);
                c.runtime_with(Runtime::ThrowIteratorResultNotAnObject, &[m], m);
                c.release(m);
                Ok(())
            },
            |c, ex| {
                let mut suppress = Label::default();
                c.e().branch(Op::JumpIfEqImm, token.0, Self::imm(COMPLETION_THROW), &mut suppress);
                c.op(Op::ReThrow, Reg(0), ex, Reg(0));
                c.bind(&mut suppress);
                Ok(())
            },
        );
        self.bind(&mut closed);
        self.bind(&mut is_done);
    }

    pub(super) fn for_in(&mut self, f: &'a ForInStatement<'a>) -> Result<(), Error> {
        let label = self.take_label();
        let mut exit = Label::default();
        let receiver = self.temp();
        self.for_right(&f.left, &f.right, receiver)?;
        self.branch_if(Op::JumpIfNullish, receiver, &mut exit);
        self.op(Op::ToObject, receiver, receiver, Reg(0));
        // The enumeration state: cache type, cache array, length, index.
        let state = self.temps(4);
        let enumeration = self.temp();
        self.op(Op::ForInEnumerate, enumeration, receiver, Reg(0));
        self.op(Op::ForInPrepare, state, enumeration, Reg(0));
        let (length, index) = (state.offset(2), state.offset(3));
        self.int(index, 0);
        let v = self.temp();
        let header = self.e().loop_header();
        self.e().branch(Op::JumpIfForInDone, index.0, length.0, &mut exit);
        self.op(Op::ForInNext, v, receiver, state);
        self.push_jump(label, true, true);
        let mut skip = Label::default();
        self.branch_if(Op::JumpIfUndefined, v, &mut skip);
        self.scoped(&Decls::for_head(&f.left), |c| {
            c.for_left(&f.left, v)?;
            c.statement(&f.body)
        })?;
        self.bind(&mut skip);
        self.bind_continues();
        self.op_n(Op::AddImm, index, index, 1);
        self.e().branch_back(Op::JumpLoop, 0, 0, header);
        self.pop_jump();
        self.bind(&mut exit);
        self.release(receiver);
        Ok(())
    }
}
