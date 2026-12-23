#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenKind {
    Ident(String),
    Int(i64),
    Str(String),
    LBrace,
    RBrace,
    LParen,
    RParen,
    LBracket,
    RBracket,
    LAngle,
    RAngle,
    Colon,
    Semi,
    Comma,
    Dot,
    DotDot,
    Question,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Bang,
    Eq,
    EqEq,
    BangEq,
    Le,
    Ge,
    AndAnd,
    OrOr,
    FatArrow,
    Eof,
}

#[derive(Debug, Clone)]
pub struct Token {
    pub kind: TokenKind,
    pub line: usize,
    pub col: usize,
}

pub fn tokenize(src: &str) -> Result<Vec<Token>, String> {
    let chars: Vec<char> = src.chars().collect();
    let mut i = 0;
    let mut line = 1;
    let mut col = 1;
    let mut out = Vec::new();

    while i < chars.len() {
        let c = chars[i];
        if c == ' ' || c == '\t' || c == '\r' {
            i += 1;
            col += 1;
            continue;
        }
        if c == '\n' {
            i += 1;
            line += 1;
            col = 1;
            continue;
        }
        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        let start_col = col;
        match c {
            '{' => { out.push(Token { kind: TokenKind::LBrace, line, col: start_col }); i += 1; col += 1; }
            '}' => { out.push(Token { kind: TokenKind::RBrace, line, col: start_col }); i += 1; col += 1; }
            '(' => { out.push(Token { kind: TokenKind::LParen, line, col: start_col }); i += 1; col += 1; }
            ')' => { out.push(Token { kind: TokenKind::RParen, line, col: start_col }); i += 1; col += 1; }
            '[' => { out.push(Token { kind: TokenKind::LBracket, line, col: start_col }); i += 1; col += 1; }
            ']' => { out.push(Token { kind: TokenKind::RBracket, line, col: start_col }); i += 1; col += 1; }
            ':' => { out.push(Token { kind: TokenKind::Colon, line, col: start_col }); i += 1; col += 1; }
            ';' => { out.push(Token { kind: TokenKind::Semi, line, col: start_col }); i += 1; col += 1; }
            ',' => { out.push(Token { kind: TokenKind::Comma, line, col: start_col }); i += 1; col += 1; }
            '?' => { out.push(Token { kind: TokenKind::Question, line, col: start_col }); i += 1; col += 1; }
            '+' => { out.push(Token { kind: TokenKind::Plus, line, col: start_col }); i += 1; col += 1; }
            '-' => { out.push(Token { kind: TokenKind::Minus, line, col: start_col }); i += 1; col += 1; }
            '*' => { out.push(Token { kind: TokenKind::Star, line, col: start_col }); i += 1; col += 1; }
            '/' => { out.push(Token { kind: TokenKind::Slash, line, col: start_col }); i += 1; col += 1; }
            '%' => { out.push(Token { kind: TokenKind::Percent, line, col: start_col }); i += 1; col += 1; }
            '.' => {
                if i + 1 < chars.len() && chars[i + 1] == '.' {
                    out.push(Token { kind: TokenKind::DotDot, line, col: start_col });
                    i += 2; col += 2;
                } else {
                    out.push(Token { kind: TokenKind::Dot, line, col: start_col });
                    i += 1; col += 1;
                }
            }
            '=' => {
                if i + 1 < chars.len() && chars[i + 1] == '=' {
                    out.push(Token { kind: TokenKind::EqEq, line, col: start_col });
                    i += 2; col += 2;
                } else if i + 1 < chars.len() && chars[i + 1] == '>' {
                    out.push(Token { kind: TokenKind::FatArrow, line, col: start_col });
                    i += 2; col += 2;
                } else {
                    out.push(Token { kind: TokenKind::Eq, line, col: start_col });
                    i += 1; col += 1;
                }
            }
            '!' => {
                if i + 1 < chars.len() && chars[i + 1] == '=' {
                    out.push(Token { kind: TokenKind::BangEq, line, col: start_col });
                    i += 2; col += 2;
                } else {
                    out.push(Token { kind: TokenKind::Bang, line, col: start_col });
                    i += 1; col += 1;
                }
            }
            '<' => {
                if i + 1 < chars.len() && chars[i + 1] == '=' {
                    out.push(Token { kind: TokenKind::Le, line, col: start_col });
                    i += 2; col += 2;
                } else {
                    out.push(Token { kind: TokenKind::LAngle, line, col: start_col });
                    i += 1; col += 1;
                }
            }
            '>' => {
                if i + 1 < chars.len() && chars[i + 1] == '=' {
                    out.push(Token { kind: TokenKind::Ge, line, col: start_col });
                    i += 2; col += 2;
                } else {
                    out.push(Token { kind: TokenKind::RAngle, line, col: start_col });
                    i += 1; col += 1;
                }
            }
            '&' => {
                if i + 1 < chars.len() && chars[i + 1] == '&' {
                    out.push(Token { kind: TokenKind::AndAnd, line, col: start_col });
                    i += 2; col += 2;
                } else {
                    return Err(format!("Unexpected `&` at {line}:{col}"));
                }
            }
            '|' => {
                if i + 1 < chars.len() && chars[i + 1] == '|' {
                    out.push(Token { kind: TokenKind::OrOr, line, col: start_col });
                    i += 2; col += 2;
                } else {
                    return Err(format!("Unexpected `|` at {line}:{col}"));
                }
            }
            '"' => {
                i += 1; col += 1;
                let mut s = String::new();
                let mut closed = false;
                while i < chars.len() {
                    let ch = chars[i];
                    if ch == '"' {
                        i += 1; col += 1;
                        closed = true;
                        break;
                    }
                    if ch == '\\' && i + 1 < chars.len() {
                        let next = chars[i + 1];
                        match next {
                            'n' => s.push('\n'),
                            't' => s.push('\t'),
                            '"' => s.push('"'),
                            '\\' => s.push('\\'),
                            other => s.push(other),
                        }
                        i += 2; col += 2;
                    } else {
                        s.push(ch);
                        i += 1; col += 1;
                    }
                }
                if !closed {
                    return Err(format!("Unterminated string literal at {line}:{start_col}"));
                }
                out.push(Token { kind: TokenKind::Str(s), line, col: start_col });
            }
            c if c.is_ascii_digit() => {
                let mut s = String::new();
                while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '_') {
                    if chars[i] != '_' {
                        s.push(chars[i]);
                    }
                    i += 1; col += 1;
                }
                let val: i64 = s.parse().map_err(|e| format!("Invalid int `{s}` at {line}:{start_col}: {e}"))?;
                out.push(Token { kind: TokenKind::Int(val), line, col: start_col });
            }
            c if c.is_ascii_alphabetic() || c == '_' => {
                let mut s = String::new();
                while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                    s.push(chars[i]);
                    i += 1; col += 1;
                }
                out.push(Token { kind: TokenKind::Ident(s), line, col: start_col });
            }
            other => {
                return Err(format!("Unexpected character `{other}` at {line}:{col}"));
            }
        }
    }
    out.push(Token { kind: TokenKind::Eof, line, col });
    Ok(out)
}
