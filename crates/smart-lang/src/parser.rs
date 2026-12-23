use crate::lexer::{tokenize, Token, TokenKind};
use smart_ir::{
    BinaryOp, BuiltinFn, CapGrant, ContractEnvelope, EffectGrant, FieldSpec, IrExpr, IrProgram,
    IrStmt, IsolationTier, MatchPat, PatchKind, ResourceBudget, UnaryOp, Val,
};
use std::collections::BTreeMap;

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
}

impl Parser {
    fn new(tokens: Vec<Token>) -> Self {
        Self { tokens, pos: 0 }
    }

    fn peek(&self) -> &Token {
        &self.tokens[self.pos.min(self.tokens.len() - 1)]
    }

    fn peek_next(&self) -> &Token {
        &self.tokens[(self.pos + 1).min(self.tokens.len() - 1)]
    }

    fn bump(&mut self) -> Token {
        let tok = self.peek().clone();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        tok
    }

    fn eat_kind(&mut self, expected: &TokenKind) -> bool {
        if &self.peek().kind == expected {
            self.bump();
            true
        } else {
            false
        }
    }

    fn expect_kind(&mut self, expected: &TokenKind) -> Result<(), String> {
        if &self.peek().kind == expected {
            self.bump();
            Ok(())
        } else {
            let t = self.peek();
            Err(format!(
                "Expected {:?}, found {:?} at {}:{}",
                expected, t.kind, t.line, t.col
            ))
        }
    }

    fn expect_ident(&mut self) -> Result<String, String> {
        let t = self.bump();
        match t.kind {
            TokenKind::Ident(s) => Ok(s),
            other => Err(format!(
                "Expected identifier, found {:?} at {}:{}",
                other, t.line, t.col
            )),
        }
    }

    fn expect_kw(&mut self, kw: &str) -> Result<(), String> {
        let s = self.expect_ident()?;
        if s == kw {
            Ok(())
        } else {
            Err(format!("Expected keyword `{kw}`, found `{s}`"))
        }
    }

    fn is_kw(&self, kw: &str) -> bool {
        matches!(&self.peek().kind, TokenKind::Ident(s) if s == kw)
    }

    fn expect_int(&mut self) -> Result<i64, String> {
        let t = self.bump();
        match t.kind {
            TokenKind::Int(n) => Ok(n),
            TokenKind::Minus => {
                let n = self.expect_int()?;
                Ok(-n)
            }
            other => Err(format!(
                "Expected integer, found {:?} at {}:{}",
                other, t.line, t.col
            )),
        }
    }

    fn expect_str(&mut self) -> Result<String, String> {
        let t = self.bump();
        match t.kind {
            TokenKind::Str(s) => Ok(s),
            other => Err(format!(
                "Expected string literal, found {:?} at {}:{}",
                other, t.line, t.col
            )),
        }
    }

    fn parse_dotted_name(&mut self) -> Result<String, String> {
        let mut name = self.expect_ident()?;
        while self.eat_kind(&TokenKind::Dot) {
            name.push('.');
            name.push_str(&self.expect_ident()?);
        }
        Ok(name)
    }

    fn parse_field_spec(&mut self) -> Result<FieldSpec, String> {
        let first = self.expect_ident()?;
        let (ty, tainted) = if first == "Tainted" {
            self.expect_kind(&TokenKind::LAngle)?;
            let inner = self.expect_ident()?;
            self.expect_kind(&TokenKind::RAngle)?;
            (inner, true)
        } else if first == "Clean" {
            self.expect_kind(&TokenKind::LAngle)?;
            let inner = self.expect_ident()?;
            self.expect_kind(&TokenKind::RAngle)?;
            (inner, false)
        } else {
            (first, false)
        };
        let optional = self.eat_kind(&TokenKind::Question);
        Ok(FieldSpec {
            ty,
            optional,
            tainted,
        })
    }

    fn parse_envelope(&mut self) -> Result<ContractEnvelope, String> {
        self.expect_kw("envelope")?;
        let cell_id = self.parse_dotted_name()?;
        self.expect_kind(&TokenKind::LBrace)?;

        let mut input_fields = BTreeMap::new();
        let mut output_fields = BTreeMap::new();
        let mut caps = Vec::new();
        let mut effects = Vec::new();
        let mut budget = ResourceBudget {
            fuel: 50_000,
            max_mem_bytes: 65_536,
            max_host_calls: 2,
            max_patch_bytes: smart_ir::DEFAULT_MAX_PATCH_BYTES,
        };
        let mut min_tier = IsolationTier::Tier0;
        let mut requires = Vec::new();
        let mut ensures = Vec::new();
        let mut signals: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
        let mut fallback: BTreeMap<String, Val> = BTreeMap::new();

        while !matches!(self.peek().kind, TokenKind::RBrace | TokenKind::Eof) {
            let section = self.expect_ident()?;
            match section.as_str() {
                "in" => {
                    self.expect_kind(&TokenKind::LBrace)?;
                    while !matches!(self.peek().kind, TokenKind::RBrace | TokenKind::Eof) {
                        let fname = self.expect_ident()?;
                        self.expect_kind(&TokenKind::Colon)?;
                        let fspec = self.parse_field_spec()?;
                        input_fields.insert(fname, fspec);
                        self.eat_kind(&TokenKind::Comma);
                    }
                    self.expect_kind(&TokenKind::RBrace)?;
                }
                "out" => {
                    self.expect_kind(&TokenKind::LBrace)?;
                    while !matches!(self.peek().kind, TokenKind::RBrace | TokenKind::Eof) {
                        let fname = self.expect_ident()?;
                        self.expect_kind(&TokenKind::Colon)?;
                        let fspec = self.parse_field_spec()?;
                        output_fields.insert(fname, fspec);
                        self.eat_kind(&TokenKind::Comma);
                    }
                    self.expect_kind(&TokenKind::RBrace)?;
                }
                "caps" => {
                    self.expect_kind(&TokenKind::LBrace)?;
                    while !matches!(self.peek().kind, TokenKind::RBrace | TokenKind::Eof) {
                        let cap_name = self.parse_dotted_name()?;
                        let mut arg_prefix = None;
                        if self.eat_kind(&TokenKind::LParen) {
                            if !matches!(self.peek().kind, TokenKind::RParen) {
                                arg_prefix = Some(self.expect_str()?);
                            }
                            self.expect_kind(&TokenKind::RParen)?;
                        }
                        let mutating = cap_name.ends_with(".write") || cap_name.ends_with(".set");
                        caps.push(CapGrant {
                            name: cap_name,
                            arg_prefix,
                            require_clean: true,
                            mutating,
                        });
                        self.eat_kind(&TokenKind::Comma);
                    }
                    self.expect_kind(&TokenKind::RBrace)?;
                }
                "effects" => {
                    self.expect_kind(&TokenKind::LBrace)?;
                    while !matches!(self.peek().kind, TokenKind::RBrace | TokenKind::Eof) {
                        let eff_name = self.parse_dotted_name()?;
                        let mut irreversible = false;
                        let mut require_clean_fields = Vec::new();
                        if self.eat_kind(&TokenKind::LParen) {
                            while !matches!(self.peek().kind, TokenKind::RParen | TokenKind::Eof) {
                                let opt = self.expect_ident()?;
                                if opt == "irreversible" {
                                    irreversible = true;
                                } else if opt == "clean" {
                                    self.expect_kind(&TokenKind::Colon)?;
                                    self.expect_kind(&TokenKind::LBracket)?;
                                    while !matches!(self.peek().kind, TokenKind::RBracket | TokenKind::Eof) {
                                        require_clean_fields.push(self.expect_str()?);
                                        self.eat_kind(&TokenKind::Comma);
                                    }
                                    self.expect_kind(&TokenKind::RBracket)?;
                                } else {
                                    return Err(format!("Unknown effect option `{opt}`"));
                                }
                                self.eat_kind(&TokenKind::Comma);
                            }
                            self.expect_kind(&TokenKind::RParen)?;
                        }
                        effects.push(EffectGrant {
                            name: eff_name,
                            irreversible,
                            require_clean_fields,
                        });
                        self.eat_kind(&TokenKind::Comma);
                    }
                    self.expect_kind(&TokenKind::RBrace)?;
                }
                "budget" => {
                    self.expect_kind(&TokenKind::LBrace)?;
                    while !matches!(self.peek().kind, TokenKind::RBrace | TokenKind::Eof) {
                        let k = self.expect_ident()?;
                        self.expect_kind(&TokenKind::Colon)?;
                        let v = self.expect_int()?;
                        match k.as_str() {
                            "fuel" => budget.fuel = v as u64,
                            "mem" => budget.max_mem_bytes = v as usize,
                            "host_calls" => budget.max_host_calls = v as u32,
                            "max_patch_bytes" => budget.max_patch_bytes = v as usize,
                            other => return Err(format!("Unknown budget key `{other}`")),
                        }
                        self.eat_kind(&TokenKind::Comma);
                    }
                    self.expect_kind(&TokenKind::RBrace)?;
                }
                "min_tier" => {
                    let t = self.expect_ident()?;
                    min_tier = match t.as_str() {
                        "Tier0" => IsolationTier::Tier0,
                        "Tier1" => IsolationTier::Tier1,
                        "Tier2" => IsolationTier::Tier2,
                        "Tier3" => IsolationTier::Tier3,
                        other => return Err(format!("Unknown isolation tier `{other}`")),
                    };
                    self.eat_kind(&TokenKind::Semi);
                }
                "requires" => {
                    requires.push(self.parse_expr()?);
                    self.eat_kind(&TokenKind::Semi);
                }
                "ensures" => {
                    ensures.push(self.parse_expr()?);
                    self.eat_kind(&TokenKind::Semi);
                }
                "signals" => {
                    self.expect_kind(&TokenKind::LBrace)?;
                    while !matches!(self.peek().kind, TokenKind::RBrace | TokenKind::Eof) {
                        let sig_name = self.expect_ident()?;
                        self.expect_kind(&TokenKind::LBrace)?;
                        let mut fields = BTreeMap::new();
                        while !matches!(self.peek().kind, TokenKind::RBrace | TokenKind::Eof) {
                            let fname = self.expect_ident()?;
                            self.expect_kind(&TokenKind::Colon)?;
                            let fspec = self.parse_field_spec()?;
                            if fspec.tainted {
                                return Err(format!(
                                    "Signal `{sig_name}.{fname}` cannot be declared Tainted"
                                ));
                            }
                            fields.insert(fname, fspec.ty);
                            self.eat_kind(&TokenKind::Comma);
                        }
                        self.expect_kind(&TokenKind::RBrace)?;
                        signals.insert(sig_name, fields);
                        self.eat_kind(&TokenKind::Comma);
                    }
                    self.expect_kind(&TokenKind::RBrace)?;
                }
                "fallback" => {
                    self.expect_kind(&TokenKind::LBrace)?;
                    while !matches!(self.peek().kind, TokenKind::RBrace | TokenKind::Eof) {
                        let fname = self.expect_ident()?;
                        self.expect_kind(&TokenKind::Colon)?;
                        let val = match self.peek().kind.clone() {
                            TokenKind::Int(n) => { self.bump(); Val::Int(n) }
                            TokenKind::Minus => { Val::Int(self.expect_int()?) }
                            TokenKind::Str(s) => { self.bump(); Val::Str(s) }
                            TokenKind::Ident(s) if s == "true" => { self.bump(); Val::Bool(true) }
                            TokenKind::Ident(s) if s == "false" => { self.bump(); Val::Bool(false) }
                            TokenKind::Ident(s) if s == "null" => { self.bump(); Val::Null }
                            TokenKind::LBracket => {
                                self.bump();
                                self.expect_kind(&TokenKind::RBracket)?;
                                Val::List(vec![])
                            }
                            other => return Err(format!("Unsupported fallback literal {:?}", other)),
                        };
                        fallback.insert(fname, val);
                        self.eat_kind(&TokenKind::Comma);
                    }
                    self.expect_kind(&TokenKind::RBrace)?;
                }
                other => return Err(format!("Unknown envelope section `{other}`")),
            }
        }

        self.expect_kind(&TokenKind::RBrace)?;
        Ok(ContractEnvelope {
            cell_id,
            input_fields,
            output_fields,
            caps,
            effects,
            budget,
            min_tier,
            requires,
            ensures,
            signals,
            fallback,
        })
    }

    fn parse_program(&mut self) -> Result<IrProgram, String> {
        let head = self.expect_ident()?;
        let kind = match head.as_str() {
            "impl" => PatchKind::Implementation,
            "guard" => PatchKind::DefensiveGuard,
            other => return Err(format!("Expected `impl` or `guard`, found `{other}`")),
        };
        let cell_id = self.parse_dotted_name()?;
        let ver_tok = self.expect_ident()?;
        let ver_str = ver_tok
            .strip_prefix('v')
            .or_else(|| ver_tok.strip_prefix('g'))
            .ok_or_else(|| format!("Expected version tag like v1 or g1, found `{ver_tok}`"))?;
        let version: u64 = ver_str
            .parse()
            .map_err(|e| format!("Invalid version `{ver_tok}`: {e}"))?;
        let body = self.parse_block()?;
        Ok(IrProgram {
            cell_id,
            version,
            kind,
            body,
        })
    }

    fn parse_block(&mut self) -> Result<Vec<IrStmt>, String> {
        self.expect_kind(&TokenKind::LBrace)?;
        let mut stmts = Vec::new();
        while !matches!(self.peek().kind, TokenKind::RBrace | TokenKind::Eof) {
            stmts.push(self.parse_stmt()?);
            self.eat_kind(&TokenKind::Semi);
        }
        self.expect_kind(&TokenKind::RBrace)?;
        Ok(stmts)
    }

    fn parse_stmt(&mut self) -> Result<IrStmt, String> {
        if self.is_kw("let") {
            self.bump();
            let name = self.expect_ident()?;
            let mut require_clean = false;
            if self.eat_kind(&TokenKind::Colon) {
                let fspec = self.parse_field_spec()?;
                if !fspec.tainted {
                    require_clean = true;
                }
            }
            self.expect_kind(&TokenKind::Eq)?;
            let expr = self.parse_expr()?;
            self.eat_kind(&TokenKind::Semi);
            return Ok(IrStmt::Let {
                name,
                require_clean,
                expr,
            });
        }
        if self.is_kw("if") {
            self.bump();
            let cond = self.parse_expr()?;
            let then_body = self.parse_block()?;
            let else_body = if self.is_kw("else") {
                self.bump();
                if self.is_kw("if") {
                    vec![self.parse_stmt()?]
                } else {
                    self.parse_block()?
                }
            } else {
                vec![]
            };
            return Ok(IrStmt::If {
                cond,
                then_body,
                else_body,
            });
        }
        if self.is_kw("for") {
            self.bump();
            let var = self.expect_ident()?;
            self.expect_kw("in")?;
            let start = self.parse_expr()?;
            self.expect_kind(&TokenKind::DotDot)?;
            let end = self.parse_expr()?;
            self.expect_kw("limit")?;
            let limit = self.expect_int()? as u64;
            let body = self.parse_block()?;
            return Ok(IrStmt::ForLimit {
                var,
                start,
                end,
                limit,
                body,
            });
        }
        if self.is_kw("emit") {
            self.bump();
            let name = self.expect_ident()?;
            self.expect_kind(&TokenKind::LBrace)?;
            let mut fields = BTreeMap::new();
            while !matches!(self.peek().kind, TokenKind::RBrace | TokenKind::Eof) {
                let k = self.expect_ident()?;
                self.expect_kind(&TokenKind::Colon)?;
                let v = self.parse_expr()?;
                fields.insert(k, v);
                self.eat_kind(&TokenKind::Comma);
            }
            self.expect_kind(&TokenKind::RBrace)?;
            self.eat_kind(&TokenKind::Semi);
            return Ok(IrStmt::EmitSignal { name, fields });
        }
        if self.is_kw("irreversible") || self.is_kw("effect") {
            let irreversible = if self.is_kw("irreversible") {
                self.bump();
                true
            } else {
                false
            };
            self.expect_kw("effect")?;
            let name = self.parse_dotted_name()?;
            self.expect_kind(&TokenKind::LBrace)?;
            let mut fields = BTreeMap::new();
            while !matches!(self.peek().kind, TokenKind::RBrace | TokenKind::Eof) {
                let k = self.expect_ident()?;
                self.expect_kind(&TokenKind::Colon)?;
                let v = self.parse_expr()?;
                fields.insert(k, v);
                self.eat_kind(&TokenKind::Comma);
            }
            self.expect_kind(&TokenKind::RBrace)?;
            self.eat_kind(&TokenKind::Semi);
            return Ok(IrStmt::EmitEffect {
                name,
                irreversible,
                fields,
            });
        }
        if self.is_kw("reject") {
            self.bump();
            let code = self.expect_str()?;
            self.eat_kind(&TokenKind::Semi);
            return Ok(IrStmt::Reject { code });
        }
        if self.is_kw("tighten_budget") {
            self.bump();
            self.expect_kind(&TokenKind::LBrace)?;
            let mut fuel = None;
            let mut max_host_calls = None;
            while !matches!(self.peek().kind, TokenKind::RBrace | TokenKind::Eof) {
                let k = self.expect_ident()?;
                self.expect_kind(&TokenKind::Colon)?;
                let v = self.expect_int()?;
                match k.as_str() {
                    "fuel" => fuel = Some(v as u64),
                    "host_calls" => max_host_calls = Some(v as u32),
                    other => return Err(format!("Unknown tighten_budget key `{other}`")),
                }
                self.eat_kind(&TokenKind::Comma);
            }
            self.expect_kind(&TokenKind::RBrace)?;
            self.eat_kind(&TokenKind::Semi);
            return Ok(IrStmt::TightenBudget {
                fuel,
                max_host_calls,
            });
        }
        if self.is_kw("return") {
            self.bump();
            let expr = self.parse_expr()?;
            self.eat_kind(&TokenKind::Semi);
            return Ok(IrStmt::Return(expr));
        }
        if self.is_kw("state") && matches!(self.peek_next().kind, TokenKind::Dot) {
            self.bump();
            self.expect_kind(&TokenKind::Dot)?;
            let m = self.expect_ident()?;
            if m != "set" {
                return Err(format!("Expected `state.set(...)` in statement, got `state.{m}`"));
            }
            self.expect_kind(&TokenKind::LParen)?;
            let key = self.expect_str()?;
            self.expect_kind(&TokenKind::Comma)?;
            let expr = self.parse_expr()?;
            self.expect_kind(&TokenKind::RParen)?;
            self.eat_kind(&TokenKind::Semi);
            return Ok(IrStmt::StateSet { key, expr });
        }
        if let TokenKind::Ident(_) = self.peek().kind {
            if matches!(self.peek_next().kind, TokenKind::Eq) {
                let name = self.expect_ident()?;
                self.expect_kind(&TokenKind::Eq)?;
                let expr = self.parse_expr()?;
                self.eat_kind(&TokenKind::Semi);
                return Ok(IrStmt::Assign { name, expr });
            }
        }
        let t = self.peek();
        Err(format!(
            "Unexpected token {:?} starting statement at {}:{}",
            t.kind, t.line, t.col
        ))
    }

    fn parse_expr(&mut self) -> Result<IrExpr, String> {
        self.parse_or()
    }

    fn parse_or(&mut self) -> Result<IrExpr, String> {
        let mut lhs = self.parse_and()?;
        while self.eat_kind(&TokenKind::OrOr) {
            let rhs = self.parse_and()?;
            lhs = IrExpr::Binary {
                op: BinaryOp::Or,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_and(&mut self) -> Result<IrExpr, String> {
        let mut lhs = self.parse_eq()?;
        while self.eat_kind(&TokenKind::AndAnd) {
            let rhs = self.parse_eq()?;
            lhs = IrExpr::Binary {
                op: BinaryOp::And,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_eq(&mut self) -> Result<IrExpr, String> {
        let mut lhs = self.parse_cmp()?;
        loop {
            let op = match self.peek().kind {
                TokenKind::EqEq => BinaryOp::Eq,
                TokenKind::BangEq => BinaryOp::Ne,
                _ => break,
            };
            self.bump();
            let rhs = self.parse_cmp()?;
            lhs = IrExpr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_cmp(&mut self) -> Result<IrExpr, String> {
        let mut lhs = self.parse_add()?;
        loop {
            let op = match self.peek().kind {
                TokenKind::LAngle => BinaryOp::Lt,
                TokenKind::Le => BinaryOp::Le,
                TokenKind::RAngle => BinaryOp::Gt,
                TokenKind::Ge => BinaryOp::Ge,
                _ => break,
            };
            self.bump();
            let rhs = self.parse_add()?;
            lhs = IrExpr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_add(&mut self) -> Result<IrExpr, String> {
        let mut lhs = self.parse_mul()?;
        loop {
            let op = match self.peek().kind {
                TokenKind::Plus => BinaryOp::Add,
                TokenKind::Minus => BinaryOp::Sub,
                _ => break,
            };
            self.bump();
            let rhs = self.parse_mul()?;
            lhs = IrExpr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_mul(&mut self) -> Result<IrExpr, String> {
        let mut lhs = self.parse_unary()?;
        loop {
            let op = match self.peek().kind {
                TokenKind::Star => BinaryOp::Mul,
                TokenKind::Slash => BinaryOp::Div,
                TokenKind::Percent => BinaryOp::Mod,
                _ => break,
            };
            self.bump();
            let rhs = self.parse_unary()?;
            lhs = IrExpr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<IrExpr, String> {
        if self.eat_kind(&TokenKind::Minus) {
            let expr = self.parse_unary()?;
            return Ok(IrExpr::Unary {
                op: UnaryOp::Neg,
                expr: Box::new(expr),
            });
        }
        if self.eat_kind(&TokenKind::Bang) {
            let expr = self.parse_unary()?;
            return Ok(IrExpr::Unary {
                op: UnaryOp::Not,
                expr: Box::new(expr),
            });
        }
        self.parse_primary()
    }

    fn parse_call_args(&mut self) -> Result<Vec<IrExpr>, String> {
        self.expect_kind(&TokenKind::LParen)?;
        let mut args = Vec::new();
        while !matches!(self.peek().kind, TokenKind::RParen | TokenKind::Eof) {
            args.push(self.parse_expr()?);
            if !self.eat_kind(&TokenKind::Comma) {
                break;
            }
        }
        self.expect_kind(&TokenKind::RParen)?;
        Ok(args)
    }

    fn parse_match_expr(&mut self) -> Result<IrExpr, String> {
        self.expect_kw("match")?;
        let scrutinee = Box::new(self.parse_expr()?);
        self.expect_kind(&TokenKind::LBrace)?;
        let mut arms = Vec::new();
        let mut default = None;

        while !matches!(self.peek().kind, TokenKind::RBrace | TokenKind::Eof) {
            let is_wildcard = matches!(&self.peek().kind, TokenKind::Ident(s) if s == "_");
            let pat = if is_wildcard {
                self.bump();
                None
            } else {
                let p = match self.peek().kind.clone() {
                    TokenKind::Int(n) => { self.bump(); MatchPat::Int(n) }
                    TokenKind::Str(s) => { self.bump(); MatchPat::Str(s) }
                    TokenKind::Ident(s) if s == "true" => { self.bump(); MatchPat::Bool(true) }
                    TokenKind::Ident(s) if s == "false" => { self.bump(); MatchPat::Bool(false) }
                    TokenKind::Ident(s) if s == "null" => { self.bump(); MatchPat::Null }
                    other => return Err(format!("Unsupported match pattern {:?}", other)),
                };
                Some(p)
            };
            self.expect_kind(&TokenKind::FatArrow)?;
            let (stmts, expr) = if matches!(self.peek().kind, TokenKind::LBrace) {
                self.expect_kind(&TokenKind::LBrace)?;
                let mut stmts = Vec::new();
                let mut tail_expr: Option<IrExpr> = None;
                while !matches!(self.peek().kind, TokenKind::RBrace | TokenKind::Eof) {
                    if self.is_kw("let")
                        || self.is_kw("if")
                        || self.is_kw("for")
                        || self.is_kw("emit")
                        || self.is_kw("effect")
                        || self.is_kw("irreversible")
                        || self.is_kw("reject")
                        || self.is_kw("return")
                        || self.is_kw("state")
                        || (matches!(self.peek().kind, TokenKind::Ident(_))
                            && matches!(self.peek_next().kind, TokenKind::Eq))
                    {
                        stmts.push(self.parse_stmt()?);
                    } else {
                        tail_expr = Some(self.parse_expr()?);
                        self.eat_kind(&TokenKind::Semi);
                        break;
                    }
                }
                self.expect_kind(&TokenKind::RBrace)?;
                (stmts, tail_expr.unwrap_or(IrExpr::LitNull))
            } else {
                (vec![], self.parse_expr()?)
            };
            self.eat_kind(&TokenKind::Comma);
            if let Some(p) = pat {
                arms.push((p, stmts, expr));
            } else {
                default = Some((stmts, Box::new(expr)));
            }
        }
        self.expect_kind(&TokenKind::RBrace)?;
        Ok(IrExpr::MatchExpr {
            scrutinee,
            arms,
            default,
        })
    }

    fn parse_primary(&mut self) -> Result<IrExpr, String> {
        if self.is_kw("match") {
            return self.parse_match_expr();
        }
        let tok = self.peek().clone();
        let mut expr = match tok.kind {
            TokenKind::Int(n) => {
                self.bump();
                IrExpr::LitInt(n)
            }
            TokenKind::Str(s) => {
                self.bump();
                IrExpr::LitStr(s)
            }
            TokenKind::LParen => {
                self.bump();
                let inner = self.parse_expr()?;
                self.expect_kind(&TokenKind::RParen)?;
                inner
            }
            TokenKind::LBracket => {
                self.bump();
                let mut items = Vec::new();
                while !matches!(self.peek().kind, TokenKind::RBracket | TokenKind::Eof) {
                    items.push(self.parse_expr()?);
                    if !self.eat_kind(&TokenKind::Comma) {
                        break;
                    }
                }
                self.expect_kind(&TokenKind::RBracket)?;
                IrExpr::List(items)
            }
            TokenKind::LBrace => {
                self.bump();
                let mut fields = BTreeMap::new();
                while !matches!(self.peek().kind, TokenKind::RBrace | TokenKind::Eof) {
                    let k = self.expect_ident()?;
                    self.expect_kind(&TokenKind::Colon)?;
                    let v = self.parse_expr()?;
                    fields.insert(k, v);
                    self.eat_kind(&TokenKind::Comma);
                }
                self.expect_kind(&TokenKind::RBrace)?;
                IrExpr::Record(fields)
            }
            TokenKind::Ident(s) => {
                self.bump();
                match s.as_str() {
                    "true" => IrExpr::LitBool(true),
                    "false" => IrExpr::LitBool(false),
                    "null" => IrExpr::LitNull,
                    "state" if matches!(self.peek().kind, TokenKind::Dot) => {
                        self.expect_kind(&TokenKind::Dot)?;
                        let m = self.expect_ident()?;
                        if m != "get" {
                            return Err(format!("Expected `state.get(...)` in expression, got `state.{m}`"));
                        }
                        self.expect_kind(&TokenKind::LParen)?;
                        let key = self.expect_str()?;
                        self.expect_kind(&TokenKind::RParen)?;
                        IrExpr::StateGet(key)
                    }
                    _ if matches!(self.peek().kind, TokenKind::LParen) => {
                        let args = self.parse_call_args()?;
                        let func = match s.as_str() {
                            "clamp" => BuiltinFn::Clamp,
                            "min" => BuiltinFn::Min,
                            "max" => BuiltinFn::Max,
                            "len" => BuiltinFn::Len,
                            "byte_len" => BuiltinFn::ByteLen,
                            "is_ascii" => BuiltinFn::IsAscii,
                            "sanitize_alnum" => BuiltinFn::SanitizeAlnum,
                            "sanitize_url" => BuiltinFn::SanitizeUrl,
                            "starts_with" => BuiltinFn::StartsWith,
                            "contains" => BuiltinFn::Contains,
                            "classify" => BuiltinFn::Classify,
                            "is_some" => BuiltinFn::IsSome,
                            "unwrap_or" => BuiltinFn::UnwrapOr,
                            "crypto_sign" => BuiltinFn::CryptoSign,
                            "crypto_verify" => BuiltinFn::CryptoVerify,
                            other => return Err(format!("Unknown builtin function `{other}`")),
                        };
                        IrExpr::CallBuiltin { func, args }
                    }
                    _ => IrExpr::Var(s),
                }
            }
            other => {
                return Err(format!(
                    "Unexpected token {:?} in expression at {}:{}",
                    other, tok.line, tok.col
                ))
            }
        };

        loop {
            if self.eat_kind(&TokenKind::Dot) {
                let field = self.expect_ident()?;
                if matches!(self.peek().kind, TokenKind::LParen) {
                    if let IrExpr::Var(ns) = expr {
                        let args = self.parse_call_args()?;
                        expr = IrExpr::CallCap {
                            cap: format!("{ns}.{field}"),
                            args,
                        };
                    } else {
                        return Err(format!("Invalid dotted method call `.{field}(...)`"));
                    }
                } else {
                    expr = IrExpr::Field {
                        target: Box::new(expr),
                        field,
                    };
                }
            } else {
                break;
            }
        }

        Ok(expr)
    }
}

pub fn parse_envelope(src: &str) -> Result<ContractEnvelope, String> {
    let tokens = tokenize(src)?;
    let mut p = Parser::new(tokens);
    let env = p.parse_envelope()?;
    if !matches!(p.peek().kind, TokenKind::Eof) {
        return Err(format!("Trailing tokens after envelope: {:?}", p.peek().kind));
    }
    Ok(env)
}

pub fn parse_program(src: &str) -> Result<IrProgram, String> {
    let tokens = tokenize(src)?;
    let mut p = Parser::new(tokens);
    let prog = p.parse_program()?;
    if !matches!(p.peek().kind, TokenKind::Eof) {
        return Err(format!("Trailing tokens after program: {:?}", p.peek().kind));
    }
    Ok(prog)
}
