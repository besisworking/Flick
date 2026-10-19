//! Лексер Flick: превращает текст исходного файла в последовательность токенов.

mod scanner;
mod token;

pub use scanner::{LexedFile, tokenize};
pub use token::{Keyword, Token, TokenKind};
