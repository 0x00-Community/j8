//! Scopes and names: entering and leaving a scope, resolving a name, reading and writing it.

use j8bytecode::{Constant, Context, ContextVariable, Op, ScopeInfo, ScopeType, VariableMode, VariableRole};
use j8framework::Error;

use super::{Binding, Bound, Compiler, DebugInfo, Level, Place, Resolved};
use crate::compiler::emit::{Label, Reg};
use crate::compiler::names::Names;
use crate::compiler::scope::{Decl, DeclKind, Decls, THIS};

impl<'a> Compiler<'a, '_> {
    /// Enters a scope declaring `decls`: a context when any of them is captured, registers for the rest.
    pub(super) fn enter(&mut self, decls: &Decls<'a>, scope_type: ScopeType) -> Result<(), Error> {
        let func = self.frames.len() - 1;
        let mark = self.mark();
        let dynamic = scope_type == ScopeType::FunctionScope && self.frame().dynamic;
        let mut slots = 0u32;
        let mut names = Names::default();
        let mut variables = Vec::new();
        let decls: Vec<&Decl<'a>> = decls.0.iter().filter(|d| !matches!(d.kind, DeclKind::NewTarget | DeclKind::Arguments) || self.used.contains(&d.key)).collect();
        for &d in &decls {
            let binding = if self.captured.contains(&d.key) {
                slots += 1;
                let mode = match d.kind {
                    DeclKind::Let => VariableMode::Let,
                    // That of a block is in the way of a `var` of an eval
                    DeclKind::Function(..) if scope_type == ScopeType::BlockScope => VariableMode::Let,
                    DeclKind::Const | DeclKind::SelfName => VariableMode::Const,
                    _ => VariableMode::Var,
                };
                let role = match d.parameter() {
                    Some(i) => VariableRole::Parameter(i),
                    None if matches!(d.kind, DeclKind::SelfName) => VariableRole::FunctionName,
                    None => VariableRole::Local,
                };
                variables.push(ContextVariable { name: d.name.into(), mode, role });
                Binding::Context(Context::MIN_SLOTS + slots - 1)
            } else {
                match d.kind {
                    DeclKind::This => Binding::Reg(Reg::THIS),
                    DeclKind::SelfName => Binding::Reg(Reg::CALLEE),
                    DeclKind::Param(i) => Binding::Reg(Reg::param(i)),
                    _ => Binding::Reg(self.temp()),
                }
            };
            names.push(Bound { name: d.name, binding, constant: matches!(d.kind, DeclKind::Const), ready: d.ready, self_name: matches!(d.kind, DeclKind::SelfName) });
        }
        let mut scope = None;
        let context = if slots > 0 {
            let info = ScopeInfo { scope_type: Some(scope_type), variables, has_extension: dynamic };
            let k = self.constant(Constant::Scope(info.clone()));
            scope = Some(k);
            let parent = self.context();
            let r = self.temp();
            if scope_type == ScopeType::FunctionScope {
                if self.levels.last().is_none_or(|l| l.func != func) {
                    self.frame().scope = Some(info);
                }
                self.op_n(Op::NewFunctionContext, r, parent, k);
            } else {
                self.op_n(Op::NewBlockContext, r, parent, k);
            }
            Some(r)
        } else {
            None
        };
        let bindings: Vec<Binding> = names.iter().map(|n| n.binding).collect();
        let locals = self.open_locals(&decls, &bindings);
        self.levels.push(Level { func, names, context, scope, dynamic, mark, switch: false, locals, class: None, saved: None });
        let hole = self.temp();
        let mut has_hole = false;
        for (d, &b) in decls.iter().zip(&bindings) {
            let skip = self.for_init_text.is_some_and(|t| !t.contains(d.name)) && matches!(b, Binding::Reg(_));
            if d.ready.is_some() && !skip {
                if !has_hole {
                    self.hole(hole);
                    has_hole = true;
                }
                self.init_binding(b, hole);
            }
        }
        for (d, b) in decls.iter().zip(bindings) {
            let fixed = match d.kind {
                DeclKind::This => Some(Reg::THIS),
                DeclKind::SelfName => Some(Reg::CALLEE),
                DeclKind::Param(i) => Some(Reg::param(i)),
                // Those of a body come after what its parameters start as, which may write the same names
                DeclKind::Function(f, _) if scope_type == ScopeType::FunctionScope && !self.frame().simple_params => {
                    self.frame().functions.push((f, b));
                    d.parameter().map(Reg::param)
                }
                DeclKind::Function(f, _) => {
                    let n = self.function_declaration(f)?;
                    self.closure(hole, n);
                    self.init_binding(b, hole);
                    None
                }
                DeclKind::NewTarget if self.frame().generator.is_some() => {
                    self.undefined(hole);
                    self.init_binding(b, hole);
                    None
                }
                DeclKind::NewTarget if self.used.contains(&d.key) => {
                    self.e().wide(Op::LoadNewTarget, hole, 0);
                    self.init_binding(b, hole);
                    None
                }
                DeclKind::Arguments if self.used.contains(&d.key) => {
                    if self.frame().simple_params && !self.frame().strict {
                        let ctx = self.context();
                        self.op(Op::NewMappedArguments, hole, ctx, Reg(0));
                    } else {
                        self.e().wide(Op::NewUnmappedArguments, hole, 0);
                    }
                    self.init_binding(b, hole);
                    None
                }
                DeclKind::Var | DeclKind::Let | DeclKind::Const | DeclKind::NewTarget | DeclKind::Arguments => None,
            };
            if let Some(r) = fixed
                && !matches!(b, Binding::Reg(own) if own == r)
            {
                self.init_binding(b, r);
            }
        }
        self.release(hole);
        Ok(())
    }

    /// The functions of a body whose parameters are not simple.
    pub(super) fn body_functions(&mut self) -> Result<(), Error> {
        let v = self.temp();
        for (f, b) in core::mem::take(&mut self.frame().functions) {
            let n = self.function_declaration(f)?;
            self.closure(v, n);
            self.init_binding(b, v);
        }
        self.release(v);
        Ok(())
    }

    /// Initializes a binding of the innermost scope with `v`.
    fn init_binding(&mut self, b: Binding, v: Reg) {
        match b {
            Binding::Reg(r) => self.mov(r, v),
            Binding::Context(slot) => {
                let ctx = self.context();
                self.op_n(Op::StoreContext, v, ctx, Self::slot(slot));
            }
            Binding::Import(_) => self.throw_const_assign(),
        }
    }

    fn slot(slot: u32) -> u16 {
        u16::try_from(slot).expect("fewer than 65536 context slots")
    }

    pub(super) fn leave(&mut self) {
        let l = self.levels.pop().expect("a scope to leave");
        self.e().close_locals(l.locals);
        self.release_to(l.mark);
    }

    fn open_locals(&mut self, decls: &[&Decl<'a>], bindings: &[Binding]) -> usize {
        let first = self.e().locals_len();
        if self.debug == DebugInfo::Omit {
            return first;
        }
        for (d, b) in decls.iter().zip(bindings) {
            if let (Binding::Reg(r), false) = (b, matches!(d.kind, DeclKind::This | DeclKind::NewTarget)) {
                self.e().open_local(d.name, *r);
            }
        }
        first
    }

    pub(super) fn scoped(&mut self, decls: &Decls<'a>, f: impl FnOnce(&mut Self) -> Result<(), Error>) -> Result<(), Error> {
        self.enter(decls, ScopeType::BlockScope)?;
        f(self)?;
        self.leave();
        Ok(())
    }

    pub(super) fn resolve(&self, name: &'a str) -> Resolved<'a> {
        let cur = self.frames.len() - 1;
        let mut depth = 0;
        for l in self.levels.iter().rev() {
            // What a function calls itself is outside the `var`s an eval gives it
            if let Some(n) = l.names.get(name).filter(|n| !(n.self_name && l.dynamic)) {
                let (place, in_context) = match n.binding {
                    Binding::Reg(_) if l.func != cur && name == THIS && l.func == 0 && self.frames.first().is_some_and(|f| !f.eval) => (Place::Global(THIS), false),
                    Binding::Reg(r) => {
                        assert_eq!(l.func, cur, "an outer function's binding `{name}` used from inside must be captured");
                        (Place::Reg(r), false)
                    }
                    Binding::Context(slot) => (Place::Context { depth, slot }, true),
                    Binding::Import(i) => (Place::Import(i), false),
                };
                return Resolved { place, constant: n.constant, tdz: n.ready.map(|r| (r, (in_context && l.func != cur) || l.switch)) };
            }
            if l.dynamic {
                return Resolved { place: Place::Lookup(name), constant: false, tdz: None };
            }
            if l.context.is_some() {
                depth += 1;
            }
        }
        if let Some(found) = self.around.scopes.as_ref().and_then(|o| o.resolve(name, depth)) {
            return found;
        }
        if self.frames.first().is_some_and(|f| f.eval) {
            return Resolved { place: Place::Lookup(name), constant: false, tdz: None };
        }
        Resolved { place: Place::Global(name), constant: false, tdz: None }
    }

    /// The register a name lives in, when reading it at `pos` is just reading that register.
    pub(super) fn register_of(&self, name: &'a str, pos: u32) -> Option<Reg> {
        let r = self.resolve(name);
        match r.place {
            Place::Reg(reg) if !r.needs_check(pos) => Some(reg),
            _ => None,
        }
    }

    pub(super) fn lookup(&self, name: &'a str) -> (Place<'a>, bool) {
        let r = self.resolve(name);
        (r.place, r.constant)
    }

    /// The context `depth` hops out from the innermost one: a context register of this frame, or a parent of the
    /// closure's context computed into `scratch`.
    fn context_at(&mut self, depth: u32, scratch: Reg) -> Reg {
        let cur = self.frames.len() - 1;
        let mut n = depth;
        for l in self.levels.iter().rev().take_while(|l| l.func == cur) {
            if let Some(r) = l.context {
                if n == 0 {
                    return r;
                }
                n -= 1;
            }
        }
        let outer = self.frame().outer;
        if n == 0 {
            return outer;
        }
        self.op_n(Op::ContextUp, scratch, outer, u16::try_from(n).expect("fewer than 65536 nested contexts"));
        scratch
    }

    pub(super) fn load(&mut self, name: &'a str, d: Reg) {
        self.load_at(name, 0, d);
    }

    /// `d = ` the name, `undefined` when it is a missing global (inside `typeof`).
    pub(super) fn load_typeof(&mut self, name: &'a str, pos: u32, d: Reg) {
        match self.resolve(name).place {
            Place::Global(g) if !matches!(g, "undefined" | "NaN" | "Infinity") => {
                let k = self.name(g);
                self.op_k(Op::LoadGlobalTypeof, d, k);
            }
            Place::Lookup(g) => self.lookup_op(Op::LoadLookupTypeof, d, g),
            _ => self.load_at(name, pos, d),
        }
    }

    /// `d = ` the name read at source position `pos`, checking the hole when the read may precede its initialization.
    pub(super) fn load_at(&mut self, name: &'a str, pos: u32, d: Reg) {
        if self.frame().prologue {
            let current = self.frame().param_dead_zone;
            let later = self.frame().param_names.iter().any(|&(n, index)| n == name && index >= current);
            if later {
                self.e().at_name(pos);
                self.hole(d);
                let k = self.name(name);
                self.op_k(Op::CheckHole, d, k);
                return;
            }
        }
        let r = self.resolve(name);
        if matches!(r.place, Place::Global(_) | Place::Lookup(_)) || r.needs_check(pos) {
            self.e().at_name(pos);
        }
        self.load_place(r.place, d);
        if r.needs_check(pos) {
            if name == THIS {
                self.e().wide(Op::CheckSuperCalled, d, 0);
            } else {
                let k = self.name(name);
                self.op_k(Op::CheckHole, d, k);
            }
        }
    }

    /// `d = ` the name without checking the hole.
    pub(super) fn load_raw(&mut self, name: &'a str, d: Reg) {
        match self.resolve(name).place {
            p @ (Place::Reg(_) | Place::Context { .. }) => self.load_place(p, d),
            _ => self.load(name, d),
        }
    }

    pub(super) fn load_place(&mut self, place: Place<'a>, d: Reg) {
        match place {
            Place::Reg(reg) => self.mov(d, reg),
            Place::Context { depth, slot } => {
                let ctx = self.context_at(depth, d);
                self.op_n(Op::LoadContext, d, ctx, Self::slot(slot));
            }
            Place::Global("undefined") => self.undefined(d),
            Place::Global("NaN") => self.number(d, f64::NAN),
            Place::Global("Infinity") => self.number(d, f64::INFINITY),
            Place::Global(g) => {
                let k = self.name(g);
                self.op_k(Op::LoadGlobal, d, k);
            }
            Place::Import(cell) => _ = self.e().wide(Op::LoadModule, d, cell.cast_unsigned()),
            Place::Lookup(g) => self.lookup_op(Op::LoadLookup, d, g),
        }
    }

    pub(super) fn store(&mut self, name: &'a str, init: bool, v: Reg) {
        self.store_at(name, init, 0, None, v);
    }

    pub(super) fn is_self_name(&self, name: &str) -> bool {
        self.levels.iter().rev().find_map(|l| l.names.get(name).map(|n| n.self_name && !l.dynamic)).unwrap_or_else(|| self.around.scopes.as_ref().is_some_and(|o| o.is_self_name(name)))
    }

    /// `store_at` for a `v` that is dead afterwards: a variable in a register is written by the instruction that
    /// computed `v` when it can be.
    pub(super) fn store_dead(&mut self, name: &'a str, init: bool, pos: u32, at: Option<u32>, v: Reg) {
        let r = self.resolve(name);
        if let Place::Reg(reg) = r.place
            && (init || (!r.needs_check(pos) && !r.constant && !self.is_self_name(name)))
            && self.e().retarget(v, reg)
        {
            return;
        }
        self.store_at(name, init, pos, at, v);
    }

    /// The name at source position `pos` `= v`; `init` initializes a declaration (no hole or const check). What can fail is placed at `at`.
    pub(super) fn store_at(&mut self, name: &'a str, init: bool, pos: u32, at: Option<u32>, v: Reg) {
        if !init && self.is_self_name(name) {
            if self.strict_here() {
                if let Some(at) = at {
                    self.at(at);
                }
                self.throw_const_assign();
            }
            return;
        }
        let r = self.resolve(name);
        if let Some(at) = at
            && !init
            && (r.constant || r.needs_check(pos) || !matches!(r.place, Place::Reg(_) | Place::Context { .. }))
        {
            self.at(at);
        }
        if !init && r.needs_check(pos) {
            let t = self.temp();
            self.load_at(name, at.unwrap_or(pos), t);
            self.release(t);
        }
        if r.constant && !init {
            self.throw_const_assign();
            return;
        }
        match r.place {
            Place::Reg(reg) => self.mov(reg, v),
            Place::Context { depth, slot } => {
                let scratch = self.temp();
                let ctx = self.context_at(depth, scratch);
                self.op_n(Op::StoreContext, v, ctx, Self::slot(slot));
                self.release(scratch);
            }
            Place::Global(g) => {
                let k = self.name(g);
                let op = if self.strict_here() { Op::StoreGlobal } else { Op::StoreGlobalSloppy };
                self.op_k(op, v, k);
            }
            Place::Import(_) => self.throw_const_assign(),
            Place::Lookup(g) => {
                let op = if self.strict_here() { Op::StoreLookupStrict } else { Op::StoreLookupSloppy };
                self.lookup_op(op, v, g);
            }
        }
    }

    /// Annex B.3.3: at a function declaration in a block, copy the block's binding to the function's `var`.
    pub(super) fn annexb_copy(&mut self, f: &'a oxc_ast::ast::Function<'a>) {
        let Some(id) = &f.id else { return };
        if !self.frame().annexb.contains(&f.span.start) {
            return;
        }
        let name = id.name.as_str();
        let mut skip = Label::default();
        if let Some(&(_, did)) = self.frame().hoists.iter().find(|h| h.0 == name) {
            self.branch_if(Op::JumpIfFalse, did, &mut skip);
        }
        let v = self.temp();
        self.load(name, v);
        let (var_level, eval) = (self.frame().var_level, self.frame().eval);
        match var_level {
            Some(level) => {
                // An `arguments` that nothing reads is not there
                let found = self.levels[level].names.get(name).map(|n| n.binding);
                let depth: u32 = self.levels[level + 1..].iter().map(|l| u32::from(l.context.is_some())).sum();
                match found {
                    Some(Binding::Reg(r)) => self.mov(r, v),
                    Some(Binding::Context(slot)) => {
                        let scratch = self.temp();
                        let ctx = self.context_at(depth, scratch);
                        self.op_n(Op::StoreContext, v, ctx, Self::slot(slot));
                    }
                    Some(Binding::Import(_)) => self.throw_const_assign(),
                    None => {}
                }
            }
            None if eval => self.lookup_op(Op::StoreLookupHoisting, v, name),
            None => {
                let k = self.name(name);
                self.op_k(Op::StoreGlobalSloppy, v, k);
            }
        }
        self.release(v);
        self.bind(&mut skip);
    }
}
