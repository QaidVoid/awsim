//! The openCypher engine: [`parse`] checks a query, [`exec`] runs it.

mod aggregate;
pub mod ast;
mod datetime;
pub mod eval;
pub mod exec;
mod functions;
mod matcher;
pub mod parse;
mod seen;
pub mod value;

#[cfg(test)]
mod tests;
