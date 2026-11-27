pub mod analysis;
pub mod ast;
pub mod eval;
pub mod functions;
pub mod methods;
pub mod parse;
pub mod token;
pub mod value;

#[cfg(test)]
mod dataview_reference;

use ast::Expr;
use parse::Parser;

/// Parse an expression string into an AST.
pub fn parse_expression(source: &str) -> Result<Expr, String> {
    Parser::new(source)?.parse()
}
