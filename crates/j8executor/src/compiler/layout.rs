//! A module's variables: one slot each in the module context, imports as cells.

use j8framework::{Error, ImportEntry, ImportName, ModuleInfo, ModuleRequest, Source};
use oxc_ast::ast::{Program, Statement, VariableDeclaration, VariableDeclarationKind};

use crate::compiler::names::Names;
use crate::compiler::scope::{DeclKind, Decls, THIS};

pub(crate) const DEFAULT_BINDING: &str = "*default*";

#[derive(Clone, Copy)]
pub(crate) enum ModuleName {
    Slot { slot: u16, lexical: bool, constant: bool },
    Import(u16),
}

/// The names of a module's top level, and what it asks of and gives to others.
pub(crate) type ModuleNames<'a> = (Names<'a, (&'a str, ModuleName)>, ModuleInfo);

pub(crate) struct Layout<'a> {
    names: Names<'a, (&'a str, ModuleName)>,
    info: ModuleInfo,
    slots: u16,
    local_exports: Vec<(&'a str, &'a str)>,
    imports: Names<'a, (&'a str, usize)>,
}

impl<'a> Layout<'a> {
    fn export_name(n: &oxc_ast::ast::ModuleExportName<'a>) -> &'a str {
        use oxc_ast::ast::ModuleExportName;
        match n {
            ModuleExportName::IdentifierName(i) => i.name.as_str(),
            ModuleExportName::IdentifierReference(i) => i.name.as_str(),
            ModuleExportName::StringLiteral(s) => s.value.as_str().unwrap_or_default(),
        }
    }

    fn request(&mut self, src: &Source<'_>, source: &oxc_ast::ast::StringLiteral<'a>, with: Option<&oxc_ast::ast::WithClause<'a>>) -> Result<usize, Error> {
        let request = ModuleRequest { specifier: source.value.as_str().unwrap_or_default().into(), module_type: Self::module_type(src, with)?.map(Box::from) };
        Ok(match self.info.requests.iter().position(|r| *r == request) {
            Some(i) => i,
            None => {
                self.info.requests.push(request);
                self.info.requests.len() - 1
            }
        })
    }

    /// The `type` of import attributes. It is the only attribute there is, and `with` the only way to write them.
    fn module_type(src: &Source<'_>, with: Option<&oxc_ast::ast::WithClause<'a>>) -> Result<Option<&'a str>, Error> {
        use oxc_ast::ast::{ImportAttributeKey, WithClauseKeyword};
        let Some(with) = with else { return Ok(None) };
        let refuse = |what: &str| Error::Syntax(format!("{}: {what}", src.file));
        if with.keyword != WithClauseKeyword::With {
            return Err(refuse("import attributes are written with 'with', not 'assert'"));
        }
        let mut found = None;
        for attribute in &with.with_entries {
            let key = match &attribute.key {
                ImportAttributeKey::Identifier(name) => name.name.as_str(),
                ImportAttributeKey::StringLiteral(text) => text.value.as_str().unwrap_or_default(),
            };
            if key != j8framework::MODULE_TYPE_ATTRIBUTE {
                return Err(refuse(&format!("'{key}' is not an import attribute there is")));
            }
            if found.replace(attribute.value.value.as_str().unwrap_or_default()).is_some() {
                return Err(refuse("the import attribute 'type' is given twice"));
            }
        }
        Ok(found)
    }

    fn declare(&mut self, name: &'a str, lexical: bool, constant: bool) {
        if self.names.get(name).is_some() {
            return;
        }
        self.names.push((name, ModuleName::Slot { slot: self.slots, lexical, constant }));
        if lexical {
            self.info.lexical.push(self.slots);
        }
        self.slots += 1;
    }

    fn variables(&mut self, v: &'a VariableDeclaration<'a>) -> Vec<&'a str> {
        let mut ds = Decls::default();
        ds.declarators(v, DeclKind::Var);
        let lexical = v.kind != VariableDeclarationKind::Var;
        let names: Vec<&'a str> = ds.0.iter().map(|x| x.name).collect();
        for &n in &names {
            self.declare(n, lexical, !matches!(v.kind, VariableDeclarationKind::Var | VariableDeclarationKind::Let));
        }
        names
    }

    fn declaration(&mut self, d: &'a oxc_ast::ast::Declaration<'a>) -> Vec<&'a str> {
        use oxc_ast::ast::Declaration;
        match d {
            Declaration::VariableDeclaration(v) => self.variables(v),
            Declaration::FunctionDeclaration(f) => {
                f.id.iter()
                    .map(|id| {
                        self.declare(id.name.as_str(), false, false);
                        id.name.as_str()
                    })
                    .collect()
            }
            Declaration::ClassDeclaration(c) => {
                c.id.iter()
                    .map(|id| {
                        self.declare(id.name.as_str(), true, false);
                        id.name.as_str()
                    })
                    .collect()
            }
            _ => Vec::new(),
        }
    }

    fn finish(mut self) -> ModuleNames<'a> {
        for (exported, local) in core::mem::take(&mut self.local_exports) {
            if let Some(&(_, idx)) = self.imports.get(local) {
                let e = self.info.imports[idx].clone();
                self.info.indirect_exports.push((exported.into(), e.request, e.name));
            } else if let Some(&(_, ModuleName::Slot { slot, .. })) = self.names.get(local) {
                self.info.local_exports.push((exported.into(), slot));
            }
        }
        self.info.slots = self.slots;
        (self.names, self.info)
    }

    pub(crate) fn of(src: &Source<'_>, program: &'a Program<'a>) -> Result<ModuleNames<'a>, Error> {
        use oxc_ast::ast::{ExportDefaultDeclarationKind, ImportDeclarationSpecifier};
        let mut l = Layout {
            names: Names::from([(THIS, ModuleName::Slot { slot: 0, lexical: false, constant: true })]),
            info: ModuleInfo::default(),
            slots: 1,
            local_exports: Vec::new(),
            imports: Names::default(),
        };
        for s in &program.body {
            match s {
                Statement::ImportDeclaration(i) => {
                    let req = l.request(src, &i.source, i.with_clause.as_deref())?;
                    for sp in i.specifiers.iter().flatten() {
                        let (local, name) = match sp {
                            ImportDeclarationSpecifier::ImportSpecifier(x) => (x.local.name.as_str(), ImportName::Named(Layout::export_name(&x.imported).into())),
                            ImportDeclarationSpecifier::ImportDefaultSpecifier(x) => (x.local.name.as_str(), ImportName::Named("default".into())),
                            ImportDeclarationSpecifier::ImportNamespaceSpecifier(x) => (x.local.name.as_str(), ImportName::Namespace),
                        };
                        let idx = u16::try_from(l.info.imports.len()).unwrap_or(u16::MAX);
                        l.info.imports.push(ImportEntry { request: req, name, local: local.into() });
                        l.names.push((local, ModuleName::Import(idx)));
                        l.imports.push((local, usize::from(idx)));
                    }
                }
                Statement::ExportDeclaration(e) => {
                    for n in l.declaration(&e.declaration) {
                        l.local_exports.push((n, n));
                    }
                }
                Statement::ExportFromDeclaration(e) => {
                    let req = l.request(src, &e.source, e.with_clause.as_deref())?;
                    for sp in &e.specifiers {
                        l.info.indirect_exports.push((Layout::export_name(&sp.exported).into(), req, ImportName::Named(Layout::export_name(&sp.local).into())));
                    }
                }
                Statement::ExportNamedDeclaration(e) => {
                    for sp in &e.specifiers {
                        l.local_exports.push((Layout::export_name(&sp.exported), Layout::export_name(&sp.local)));
                    }
                }
                Statement::ExportDefaultDeclaration(e) => {
                    let local = match &e.declaration {
                        ExportDefaultDeclarationKind::FunctionDeclaration(f) => {
                            let n = f.id.as_ref().map_or(DEFAULT_BINDING, |id| id.name.as_str());
                            l.declare(n, false, false);
                            n
                        }
                        ExportDefaultDeclarationKind::ClassDeclaration(c) => {
                            let n = c.id.as_ref().map_or(DEFAULT_BINDING, |id| id.name.as_str());
                            l.declare(n, true, false);
                            n
                        }
                        _ => {
                            l.declare(DEFAULT_BINDING, true, false);
                            DEFAULT_BINDING
                        }
                    };
                    l.local_exports.push(("default", local));
                }
                Statement::ExportAllDeclaration(e) => {
                    let req = l.request(src, &e.source, e.with_clause.as_deref())?;
                    match &e.exported {
                        Some(n) => l.info.indirect_exports.push((Layout::export_name(n).into(), req, ImportName::Namespace)),
                        None => l.info.star_exports.push(req),
                    }
                }
                Statement::VariableDeclaration(v) => _ = l.variables(v),
                Statement::FunctionDeclaration(f) => {
                    if let Some(id) = &f.id {
                        l.declare(id.name.as_str(), false, false);
                    }
                }
                Statement::ClassDeclaration(c) => {
                    if let Some(id) = &c.id {
                        l.declare(id.name.as_str(), true, false);
                    }
                }
                _ => {}
            }
        }
        let mut vars = Decls::default();
        vars.vars(&program.body);
        for d in &vars.0 {
            l.declare(d.name, false, false);
        }
        Ok(l.finish())
    }
}
