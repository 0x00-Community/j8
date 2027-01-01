use std::collections::HashSet;

use j8framework::Error;
use oxc_ast::{
    AstKind,
    ast::{Expression, Program},
};
use oxc_semantic::SemanticBuilderReturn;
use oxc_span::{GetSpan, Span};

use crate::compiler::redeclare::Redeclarations;

/// The caller's nearest non-arrow this environment, as used by PerformEval.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EvalCaller {
    #[default]
    Script,
    Function,
    Method,
    Derived,
    Initializer,
}

impl EvalCaller {
    pub fn encode(self, strict: bool) -> i32 {
        let context = match self {
            Self::Script => 0,
            Self::Function => 1,
            Self::Method => 2,
            Self::Derived => 3,
            Self::Initializer => 4,
        };
        (context << 1) | i32::from(strict)
    }

    pub fn decode(value: Option<f64>) -> (Self, bool) {
        // Bytecode that predates caller metadata only supplies the strict bit.
        let value = value.unwrap_or_default();
        for caller in [Self::Script, Self::Function, Self::Method, Self::Derived, Self::Initializer] {
            if f64::from(caller.encode(false)) == value {
                return (caller, false);
            }
            if f64::from(caller.encode(true)) == value {
                return (caller, true);
            }
        }
        (Self::Script, false)
    }

    pub(crate) fn in_function(self) -> bool {
        self != Self::Script
    }

    pub(crate) fn has_home(self) -> bool {
        matches!(self, Self::Method | Self::Derived | Self::Initializer)
    }

    pub(crate) fn check(self, file: &str, program: &Program<'_>, checked: &SemanticBuilderReturn<'_>) -> Result<(), Error> {
        let mut inherited_super = HashSet::new();
        let nodes = checked.semantic.nodes();
        if self.has_home() {
            for (id, node) in nodes.iter_enumerated() {
                let kind = node.kind();
                let span = kind.span();
                let ancestors = nodes.ancestor_kinds(id);
                match kind {
                    AstKind::Super(_) => {
                        let allowed = match ancestors.clone().next() {
                            Some(AstKind::CallExpression(call)) if matches!(call.callee, Expression::Super(_)) => (self == Self::Derived).then_some((SUPER_CALL, call.span)),
                            Some(AstKind::StaticMemberExpression(_) | AstKind::ComputedMemberExpression(_)) => Some((SUPER_PROPERTY, span)),
                            _ => None,
                        };
                        if let Some(allowed) = allowed.filter(|_| inherits_eval_context(ancestors, span)) {
                            inherited_super.insert(allowed);
                        }
                    }
                    AstKind::IdentifierReference(id) if self == Self::Initializer && id.name == "arguments" && inherits_eval_context(ancestors, span) => {
                        return Err(Error::Syntax(format!("{file}: 'arguments' is not allowed in class initializer eval")));
                    }
                    _ => {}
                }
            }
        }

        // The AST is parsed as Script. Discard only contextual diagnostics tied
        // to the exact AST nodes that inherit the caller's this environment.
        for d in checked.diagnostics.errors() {
            let allowed = d.labels.iter().any(|label| {
                let span = Span::new(label.offset(), label.offset().saturating_add(label.len()));
                inherited_super.contains(&(d.message.as_ref(), span))
            });
            if !allowed && !Redeclarations::is_about(&d.message) {
                return Err(Error::Syntax(format!("{file}: {d}")));
            }
        }
        Redeclarations::check(file, program, checked)
    }
}

const SUPER_CALL: &str = "Super calls are not permitted outside constructors or in nested functions inside constructors.";
const SUPER_PROPERTY: &str = "'super' can only be referenced in members of derived classes or object literal expressions.";

fn inherits_eval_context<'a>(ancestors: impl Iterator<Item = AstKind<'a>>, span: Span) -> bool {
    !ancestors.into_iter().any(|kind| match kind {
        AstKind::Function(_) | AstKind::StaticBlock(_) => true,
        AstKind::PropertyDefinition(p) => p.value.as_ref().is_some_and(|value| value.span().contains_inclusive(span)),
        _ => false,
    })
}
