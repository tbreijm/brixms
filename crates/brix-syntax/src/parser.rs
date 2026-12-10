//! Recursive-descent parser for `.brix` (ADR-0010, L1).

use crate::ast::*;
use crate::lexer::{self, Token, TokenKind};
use crate::source_map::{self, IdentOccurrence, ItemSourceInfo, SourceMap, SourceSpan};

/// A parse error with a human-readable message and optional source location.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseError {
    pub message: String,
    pub line: Option<usize>,
    pub col: Option<usize>,
}

impl ParseError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            line: None,
            col: None,
        }
    }

    pub fn at(message: impl Into<String>, line: usize, col: usize) -> Self {
        Self {
            message: message.into(),
            line: Some(line),
            col: Some(col),
        }
    }
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let (Some(line), Some(col)) = (self.line, self.col) {
            write!(f, "Parse error at {}:{}: {}", line, col, self.message)
        } else {
            write!(f, "Parse error: {}", self.message)
        }
    }
}

impl ParseError {
    /// A resource refusal (ADR-0022 D6/D8). Distinguished in the message so a
    /// caller can tell "this source is malformed" from "this verifier declined
    /// to spend the resources", which are different facts.
    pub fn limit(exceeded: crate::LimitExceeded) -> Self {
        ParseError::new(format!("resource limit exceeded: {exceeded}"))
    }
}

impl std::error::Error for ParseError {}

/// Parse a `.brix` source string into a [`Module`].
///
/// Unbounded, for ordinary in-process callers that already control their own
/// input. A verifier re-deriving a manifest from *supplied* source must use
/// [`parse_bounded`] instead (ADR-0022 D6) — there the source is
/// attacker-controlled and the frontend is inside the trusted closure.
pub fn parse(source: &str) -> Result<Module, ParseError> {
    parse_bounded(source, crate::ParseLimits::generous())
}

/// Parse under explicit resource bounds (ADR-0022 D6).
///
/// Every bound is enforced *before* the work it governs: source length before
/// tokenization, token count as tokens are produced, and nesting depth before
/// each recursive descent. A refusal is a typed error and never a partial
/// module; there is no permissive retry.
pub fn parse_bounded(source: &str, limits: crate::ParseLimits) -> Result<Module, ParseError> {
    let (module, _source_map) = parse_bounded_with_source_map(source, limits)?;
    Ok(module)
}

/// Parse under explicit resource bounds (ADR-0022 D6), also returning a sidecar
/// [`SourceMap`] recording where each top-level item — and each identifier
/// token inside it — came from.
///
/// Runs the *exact same* parse as [`parse_bounded`] (which is defined in terms
/// of this function and simply discards the map), so the two can never return
/// different [`Module`]s for the same input.
pub fn parse_bounded_with_source_map(
    source: &str,
    limits: crate::ParseLimits,
) -> Result<(Module, SourceMap), ParseError> {
    let tokens = lexer::lex_bounded(source, limits)?;
    let mut parser = Parser::new(tokens, limits);
    let module = parser.parse_module()?;
    Ok((
        module,
        SourceMap {
            items: parser.item_source,
        },
    ))
}

struct CallableContracts {
    requires: Option<Expr>,
    ensures: Option<Expr>,
    converts: Option<String>,
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    limits: crate::ParseLimits,
    /// Current recursive-descent depth. Incremented on entry to each
    /// recursive expression rule and decremented on exit, so the bound tracks
    /// live stack rather than total rule applications.
    depth: usize,
    relational_filter: bool,
    /// Sidecar per-item source info, recorded as each top-level item is
    /// parsed (see [`Self::parse_module`]). Never consulted by parsing itself
    /// — purely an additional recording alongside it.
    item_source: Vec<ItemSourceInfo>,
}

impl Parser {
    fn new(tokens: Vec<Token>, limits: crate::ParseLimits) -> Self {
        Self {
            tokens,
            pos: 0,
            limits,
            depth: 0,
            relational_filter: false,
            item_source: Vec::new(),
        }
    }

    /// Charge one level of nesting, refusing **before** the recursive call so
    /// a deep input is rejected rather than overflowing the stack.
    fn enter(&mut self) -> Result<(), ParseError> {
        if self.depth >= self.limits.max_nesting_depth {
            return Err(ParseError::limit(crate::LimitExceeded::NestingDepth {
                limit: self.limits.max_nesting_depth,
            }));
        }
        self.depth += 1;
        Ok(())
    }

    fn leave(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    fn current(&self) -> &Token {
        if self.pos < self.tokens.len() {
            &self.tokens[self.pos]
        } else {
            self.tokens.last().expect("tokens is never empty")
        }
    }

    fn peek(&self) -> &TokenKind {
        &self.current().kind
    }

    fn is_at_end(&self) -> bool {
        matches!(self.peek(), TokenKind::Eof)
    }

    fn advance(&mut self) -> &Token {
        if !self.is_at_end() {
            self.pos += 1;
        }
        &self.tokens[self.pos - 1]
    }

    fn check(&self, kind: &TokenKind) -> bool {
        self.peek() == kind
    }

    fn error(&self, msg: impl Into<String>) -> ParseError {
        let tok = self.current();
        ParseError::at(msg, tok.line, tok.col)
    }

    fn consume(&mut self, expected: TokenKind, context: &str) -> Result<&Token, ParseError> {
        if self.check(&expected) {
            Ok(self.advance())
        } else {
            Err(self.error(format!(
                "Expected {:?}, found {:?} in {}",
                expected,
                self.peek(),
                context
            )))
        }
    }

    fn expect_ident(&mut self, context: &str) -> Result<(String, Token), ParseError> {
        match self.peek().clone() {
            TokenKind::Ident(s) => {
                let tok = self.advance().clone();
                Ok((s, tok))
            }
            TokenKind::Key => {
                let tok = self.advance().clone();
                Ok(("key".to_string(), tok))
            }
            TokenKind::Group => {
                let tok = self.advance().clone();
                Ok(("group".to_string(), tok))
            }
            TokenKind::By => {
                let tok = self.advance().clone();
                Ok(("by".to_string(), tok))
            }
            TokenKind::Rel => {
                let tok = self.advance().clone();
                Ok(("rel".to_string(), tok))
            }
            TokenKind::Select => {
                let tok = self.advance().clone();
                Ok(("select".to_string(), tok))
            }
            TokenKind::Export => {
                let tok = self.advance().clone();
                Ok(("export".to_string(), tok))
            }
            TokenKind::Per => {
                let tok = self.advance().clone();
                Ok(("per".to_string(), tok))
            }
            other => Err(self.error(format!(
                "Expected identifier, found {:?} in {}",
                other, context
            ))),
        }
    }

    fn expect_field_name(&mut self, context: &str) -> Result<String, ParseError> {
        let name = match self.peek() {
            TokenKind::Audit => "audit",
            TokenKind::Rule => "rule",
            _ => return self.expect_ident(context).map(|(name, _)| name),
        };
        self.advance();
        Ok(name.into())
    }

    fn expect_contextual_ident(&mut self, expected: &str, context: &str) -> Result<(), ParseError> {
        match self.peek() {
            TokenKind::Ident(actual) if actual == expected => {
                self.advance();
                Ok(())
            }
            other => Err(self.error(format!(
                "Expected '{expected}', found {other:?} in {context}"
            ))),
        }
    }

    fn parse_qualified_name(&mut self, context: &str) -> Result<String, ParseError> {
        let mut name = self.expect_ident(context)?.0;
        while self.check(&TokenKind::ColonColon) {
            self.advance();
            let seg = self.expect_ident(&format!("{context} segment"))?.0;
            name.push_str("::");
            name.push_str(&seg);
        }
        Ok(name)
    }

    fn is_record_literal_ahead(&self) -> bool {
        if let TokenKind::Ident(id) = self.peek() {
            let mut scan = self.pos;
            let mut last_id = id.clone();
            scan += 1;
            while scan + 1 < self.tokens.len() && self.tokens[scan].kind == TokenKind::ColonColon {
                match &self.tokens[scan + 1].kind {
                    TokenKind::Ident(seg) => {
                        last_id = seg.clone();
                        scan += 2;
                    }
                    _ => break,
                }
            }
            if !last_id
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_uppercase())
            {
                return false;
            }
            if scan < self.tokens.len()
                && self.tokens[scan].kind == TokenKind::OpenBrace
                && scan + 1 < self.tokens.len()
            {
                match &self.tokens[scan + 1].kind {
                    TokenKind::CloseBrace => return true,
                    TokenKind::Ident(_)
                    | TokenKind::Key
                    | TokenKind::Group
                    | TokenKind::By
                    | TokenKind::Rel
                    | TokenKind::Select
                    | TokenKind::Export
                    | TokenKind::Per
                        if scan + 2 < self.tokens.len() =>
                    {
                        return self.tokens[scan + 2].kind == TokenKind::Colon;
                    }
                    _ => {}
                }
            }
        }
        false
    }

    fn parse_comma_separated<T>(
        &mut self,
        end_kind: TokenKind,
        mut parse_elem: impl FnMut(&mut Self) -> Result<T, ParseError>,
    ) -> Result<Vec<T>, ParseError> {
        let mut list = Vec::new();
        if !self.check(&end_kind) && !self.is_at_end() {
            loop {
                list.push(parse_elem(self)?);
                if self.check(&TokenKind::Comma) {
                    self.advance();
                    if self.check(&end_kind) {
                        break;
                    }
                } else {
                    break;
                }
            }
        }
        Ok(list)
    }

    fn parse_module(&mut self) -> Result<Module, ParseError> {
        let mut items = Vec::new();
        while !self.is_at_end() {
            let start_pos = self.pos;
            let item = self.parse_item()?;
            self.record_item_source(&item, start_pos, self.pos);
            items.push(item);
        }
        Ok(Module { items })
    }

    /// Record the span and identifier-token occurrences of the item that was
    /// just parsed from token range `[start_pos, end_pos)`. Purely additive
    /// bookkeeping for [`SourceMap`] — never observed by the parse itself.
    fn record_item_source(&mut self, item: &Item, start_pos: usize, end_pos: usize) {
        if start_pos >= end_pos || end_pos > self.tokens.len() {
            return;
        }
        let start_tok = &self.tokens[start_pos];
        let end_tok = &self.tokens[end_pos - 1];
        let span = SourceSpan {
            start_line: start_tok.line,
            start_col: start_tok.col,
            end_line: end_tok.line,
            end_col: end_tok.col,
        };
        let mut idents = Vec::new();
        for tok in &self.tokens[start_pos..end_pos] {
            if let TokenKind::Ident(name) = &tok.kind {
                idents.push(IdentOccurrence {
                    name: name.clone(),
                    line: tok.line,
                    col: tok.col,
                });
            }
        }
        let (kind, name) = source_map::item_kind_name(item);
        self.item_source.push(ItemSourceInfo {
            kind,
            name,
            span,
            idents,
        });
    }

    fn parse_item(&mut self) -> Result<Item, ParseError> {
        match self.peek() {
            TokenKind::Use => {
                self.advance();
                let path = self.parse_use_path()?;
                if self.check(&TokenKind::For) {
                    self.advance();
                    if !matches!(self.peek(), TokenKind::Ident(word) if word == "world") {
                        return Err(self.error("expected 'world' after 'for' in import"));
                    }
                    self.advance();
                    Ok(Item::UseWorld(path))
                } else {
                    Ok(Item::Use(path))
                }
            }
            TokenKind::Config => {
                self.advance();
                self.parse_config_decl().map(Item::Config)
            }
            TokenKind::Regime => {
                self.advance();
                self.parse_regime_decl().map(Item::Regime)
            }
            TokenKind::Rule => {
                self.advance();
                self.parse_rule_decl().map(Item::Rule)
            }
            TokenKind::Fn => {
                self.advance();
                self.parse_callable().map(Item::Fn)
            }
            TokenKind::Let => {
                self.advance();
                self.parse_let_decl().map(Item::Let)
            }
            TokenKind::Show => {
                self.advance();
                self.parse_expr().map(Item::Show)
            }
            TokenKind::Witness => {
                self.advance();
                let name = self.expect_ident("witness declaration")?.0;
                self.consume(TokenKind::Equals, "witness declaration")?;
                let value = self.parse_expr()?;
                Ok(Item::Witness { name, value })
            }
            TokenKind::Propose => {
                self.advance();
                self.parse_propose_decl().map(Item::Propose)
            }
            TokenKind::Commit => {
                self.advance();
                self.parse_commit_decl().map(Item::Commit)
            }
            TokenKind::Input => {
                self.advance();
                self.parse_input_decl().map(Item::Input)
            }
            TokenKind::Decide => {
                self.advance();
                self.parse_decide_decl().map(Item::Decide)
            }
            TokenKind::Export => {
                self.advance();
                if self.check(&TokenKind::Export) {
                    return Err(self.error("redundant 'export' modifier"));
                }
                if self.check(&TokenKind::Use) {
                    return Err(self.error("'export' cannot be applied to 'use'"));
                }
                self.enter()?;
                let inner = self.parse_item();
                self.leave();
                let inner = inner?;
                if matches!(inner, Item::Export(_)) {
                    return Err(self.error("redundant 'export' modifier"));
                }
                if matches!(inner, Item::Use(_) | Item::UseWorld(_)) {
                    return Err(self.error("'export' cannot be applied to 'use'"));
                }
                if matches!(&inner, Item::RelDerived(rel) if rel.internal) {
                    return Err(self.error("'export' cannot be applied to an internal relation"));
                }
                Ok(Item::Export(Box::new(inner)))
            }
            TokenKind::Rel => {
                self.advance();
                if self.check(&TokenKind::Input) {
                    self.advance();
                    self.parse_rel_input_decl().map(Item::RelInput)
                } else if matches!(self.peek(), TokenKind::Ident(s) if s == "derived") {
                    self.advance();
                    self.parse_rel_derived_decl(false).map(Item::RelDerived)
                } else if matches!(self.peek(), TokenKind::Ident(s) if s == "internal") {
                    self.advance();
                    self.expect_contextual_ident("derived", "internal relation")?;
                    let mut relation = self.parse_rel_derived_decl(false)?;
                    relation.internal = true;
                    Ok(Item::RelDerived(relation))
                } else if matches!(self.peek(), TokenKind::Ident(s) if s == "check") {
                    self.advance();
                    self.parse_rel_derived_decl(true).map(Item::RelDerived)
                } else {
                    Err(self
                        .error("Expected 'input', 'derived', 'internal', or 'check' after 'rel'"))
                }
            }
            // `newtype`, `type`, and `assume` are contextual item introducers
            // (ADR-0048). They stay identifiers everywhere else, so a binding
            // named `newtype` keeps parsing.
            TokenKind::Ident(s) if s == "newtype" => {
                self.advance();
                self.parse_newtype_decl().map(Item::Newtype)
            }
            TokenKind::Ident(s) if s == "type" => {
                self.advance();
                self.parse_type_def().map(Item::TypeDef)
            }
            TokenKind::Ident(s) if s == "assume" => {
                self.advance();
                let name = self.expect_ident("assume name")?.0;
                Ok(Item::Assume(name))
            }
            TokenKind::Ident(s) if s == "query" => {
                self.advance();
                self.parse_query_decl().map(Item::Query)
            }
            other => Err(self.error(format!("Unexpected token {:?} at top-level item", other))),
        }
    }

    fn parse_rel_input_decl(&mut self) -> Result<RelInputDecl, ParseError> {
        let name = self.expect_ident("rel input name")?.0;
        self.consume(TokenKind::Colon, "rel input ':'")?;
        let ty = self.parse_ty()?;
        self.consume(TokenKind::Key, "rel input 'key'")?;
        let key_fields = if self.check(&TokenKind::OpenParen) {
            self.advance();
            let fields = self.parse_comma_separated(TokenKind::CloseParen, |p| {
                p.expect_field_name("key field name")
            })?;
            self.consume(TokenKind::CloseParen, "rel input key list ')'")?;
            fields
        } else {
            let field = self.expect_field_name("key field name")?;
            vec![field]
        };
        let mut constraints = Vec::<RelInputConstraint>::new();
        while matches!(self.peek(), TokenKind::Ident(word) if word == "constraint") {
            self.advance();
            let name = self.expect_ident("input constraint name")?.0;
            if constraints.iter().any(|constraint| constraint.name == name) {
                return Err(self.error(format!("duplicate input constraint '{name}'")));
            }
            self.consume(TokenKind::Where, "input constraint 'where'")?;
            let predicate = self.parse_expr()?;
            if !matches!(self.peek(), TokenKind::Ident(word) if word == "message") {
                return Err(self.error("expected 'message' after input constraint predicate"));
            }
            self.advance();
            let TokenKind::Str(message) = self.peek() else {
                return Err(self.error("expected an input constraint message string"));
            };
            let message = message.clone();
            self.advance();
            constraints.push(RelInputConstraint {
                name,
                predicate,
                message,
            });
        }
        let valid_time = self.parse_valid_time_decl()?;
        Ok(RelInputDecl {
            name,
            ty,
            key_fields,
            constraints,
            valid_time,
        })
    }

    fn parse_valid_time_decl(&mut self) -> Result<Option<ValidTime>, ParseError> {
        if !matches!(self.peek(), TokenKind::Ident(word) if word == "valid") {
            return Ok(None);
        }
        self.advance();
        self.consume(TokenKind::From, "valid-time 'from'")?;
        let from = self.expect_field_name("valid-from field")?;
        let until = if matches!(self.peek(), TokenKind::Ident(word) if word == "until") {
            self.advance();
            Some(self.expect_field_name("valid-to field")?)
        } else {
            None
        };
        if until.as_ref() == Some(&from) {
            return Err(self.error("valid-from and valid-to fields must differ"));
        }
        Ok(Some(ValidTime { from, until }))
    }

    fn parse_rel_sources(&mut self) -> Result<(Vec<RelBinding>, Vec<String>), ParseError> {
        let mut sources = Vec::new();
        let mut cross_joins = Vec::new();
        let mut cross = false;
        loop {
            let var = self.expect_ident("relation binding variable")?.0;
            let relation = if self.check(&TokenKind::In) {
                self.advance();
                self.parse_qualified_name("relation name")?
            } else {
                var.clone()
            };
            if cross {
                cross_joins.push(var.clone());
            }
            sources.push(RelBinding { var, relation });
            cross = matches!(self.peek(), TokenKind::Ident(word) if word == "cross");
            if cross {
                self.advance();
                self.expect_contextual_ident("join", "cross join")?;
            } else if self.check(&TokenKind::Comma) {
                self.advance();
            } else {
                break;
            }
        }
        Ok((sources, cross_joins))
    }

    fn parse_having(&mut self) -> Result<Option<Expr>, ParseError> {
        if matches!(self.peek(), TokenKind::Ident(word) if word == "having") {
            self.advance();
            return self.parse_relational_filter(false).map(Some);
        }
        Ok(None)
    }

    fn parse_rel_derived_decl(
        &mut self,
        declared_check: bool,
    ) -> Result<RelDerivedDecl, ParseError> {
        let name = self.expect_ident("relation name")?.0;
        let check = if declared_check {
            Some(self.parse_rel_check()?)
        } else {
            None
        };
        self.consume(TokenKind::Equals, "rel derived '='")?;
        if matches!(self.peek(), TokenKind::Ident(word) if word == "closure") {
            self.advance();
            let relation = self.parse_qualified_name("closure edge relation")?;
            self.consume(TokenKind::From, "closure 'from'")?;
            let from = self.expect_field_name("closure source field")?;
            self.expect_contextual_ident("to", "closure 'to'")?;
            let to = self.expect_field_name("closure target field")?;
            let witness = self.check(&TokenKind::Witness);
            if witness {
                self.advance();
            }
            return Ok(RelDerivedDecl {
                name,
                check,
                internal: false,
                valid_time: self.parse_valid_time_decl()?,
                query: RelQuery {
                    union_keys: None,
                    union_distinct: false,
                    select: Expr::Bool(true),
                    from: vec![RelBinding {
                        var: "edges".into(),
                        relation,
                    }],
                    where_clause: None,
                    exists: None,
                    optional: None,
                    otherwise: None,
                    group_by: Vec::new(),
                    cross_joins: Vec::new(),
                    having: None,
                    union_projections: Vec::new(),
                    closure: Some(RelClosure { from, to, witness }),
                },
            });
        }
        if matches!(self.peek(), TokenKind::Ident(s) if s == "union") {
            self.advance();
            let union_distinct = if matches!(self.peek(), TokenKind::Ident(s) if s == "distinct") {
                self.advance();
                true
            } else {
                false
            };
            let mut sources = Vec::new();
            let mut union_projections = Vec::new();
            loop {
                sources.push(self.parse_qualified_name("union source relation")?);
                let projection = if matches!(self.peek(), TokenKind::Ident(word) if word == "as") {
                    self.advance();
                    Some(self.parse_expr()?)
                } else {
                    None
                };
                union_projections.push(projection);
                if !self.check(&TokenKind::Comma) {
                    break;
                }
                self.advance();
            }
            if sources.len() < 2 {
                return Err(self.error("union requires at least two source relations"));
            }
            if union_projections.iter().all(Option::is_none) {
                union_projections.clear();
            }
            let union_keys = if union_distinct {
                if self.check(&TokenKind::Key) {
                    return Err(self.error(
                        "'union distinct' deduplicates over whole row values and does not accept a 'key' clause",
                    ));
                }
                None
            } else {
                self.consume(TokenKind::Key, "union 'key'")?;
                let keys = if self.check(&TokenKind::OpenParen) {
                    self.advance();
                    let keys = self.parse_comma_separated(TokenKind::CloseParen, |p| {
                        p.expect_field_name("union key field")
                    })?;
                    self.consume(TokenKind::CloseParen, "union key ')'")?;
                    keys
                } else {
                    vec![self.expect_field_name("union key field")?]
                };
                if keys.is_empty() {
                    return Err(self.error("union key list cannot be empty"));
                }
                Some(keys)
            };
            let from = sources
                .into_iter()
                .enumerate()
                .map(|(idx, relation)| RelBinding {
                    var: match idx {
                        0 => "left".into(),
                        1 => "right".into(),
                        _ => format!("src_{idx}"),
                    },
                    relation,
                })
                .collect();
            return Ok(RelDerivedDecl {
                name,
                check,
                internal: false,
                valid_time: self.parse_valid_time_decl()?,
                query: RelQuery {
                    union_keys,
                    union_distinct,
                    select: Expr::AnonRecord(Vec::new()),
                    from,
                    where_clause: None,
                    exists: None,
                    optional: None,
                    otherwise: None,
                    group_by: Vec::new(),
                    cross_joins: Vec::new(),
                    having: None,
                    union_projections,
                    closure: None,
                },
            });
        }
        self.consume(TokenKind::Select, "rel derived 'select'")?;
        let select = self.parse_expr()?;
        self.consume(TokenKind::From, "rel derived 'from'")?;
        let (from, cross_joins) = self.parse_rel_sources()?;
        let optional = if matches!(self.peek(), TokenKind::Ident(word) if word == "optional") {
            self.advance();
            let var = self.expect_ident("optional relation binding")?.0;
            self.consume(TokenKind::In, "optional relation 'in'")?;
            let relation = self.parse_qualified_name("optional relation name")?;
            self.expect_contextual_ident("on", "optional join 'on'")?;
            let predicate = self.parse_expr()?;
            Some(Box::new(RelOptionalJoin {
                binding: RelBinding { var, relation },
                predicate,
            }))
        } else {
            None
        };
        let otherwise = if self.check(&TokenKind::Otherwise) {
            self.advance();
            Some(Box::new(self.parse_expr()?))
        } else {
            None
        };
        let mut exists = None;
        let where_clause = if self.check(&TokenKind::Where) {
            self.advance();
            let filter = if self.starts_existence() {
                None
            } else {
                Some(self.parse_relational_filter(true)?)
            };
            if self.starts_existence_conjunct() {
                self.advance();
            }
            if self.starts_existence() {
                let negated = self.check(&TokenKind::Not);
                if negated {
                    self.advance();
                }
                self.consume(TokenKind::Exists, "correlated exists")?;
                let var = self.expect_ident("not-exists binding variable")?.0;
                self.consume(TokenKind::In, "not-exists 'in'")?;
                let relation = self.parse_qualified_name("not-exists relation name")?;
                self.consume(TokenKind::Where, "not-exists 'where'")?;
                let predicate = self.parse_relational_filter(false)?;
                exists = Some(RelExists {
                    negated,
                    binding: RelBinding { var, relation },
                    predicate,
                });
            }
            filter
        } else {
            None
        };
        let group_by = if self.check(&TokenKind::Group) {
            self.advance();
            self.consume(TokenKind::By, "group 'by'")?;
            let mut exprs = Vec::new();
            loop {
                exprs.push(self.parse_expr()?);
                if self.check(&TokenKind::Comma) {
                    self.advance();
                } else {
                    break;
                }
            }
            exprs
        } else {
            Vec::new()
        };
        let having = self.parse_having()?;
        let valid_time = self.parse_valid_time_decl()?;
        Ok(RelDerivedDecl {
            name,
            check,
            internal: false,
            valid_time,
            query: RelQuery {
                union_keys: None,
                union_distinct: false,
                select,
                from,
                where_clause,
                exists,
                optional,
                otherwise,
                group_by,
                cross_joins,
                having,
                union_projections: Vec::new(),
                closure: None,
            },
        })
    }

    fn parse_rel_check(&mut self) -> Result<RelCheck, ParseError> {
        if !matches!(self.peek(), TokenKind::Ident(word) if word == "severity") {
            return Err(self.error("expected 'severity' after check name"));
        }
        self.advance();
        let severity = match self.peek() {
            TokenKind::Ident(word) if word == "error" => CheckSeverity::Error,
            TokenKind::Ident(word) if word == "warning" => CheckSeverity::Warning,
            TokenKind::Ident(word) if word == "report" => CheckSeverity::Report,
            TokenKind::Ident(word) if word == "info" => CheckSeverity::Info,
            _ => {
                return Err(
                    self.error("expected check severity 'error', 'warning', 'report', or 'info'")
                )
            }
        };
        self.advance();
        if !matches!(self.peek(), TokenKind::Ident(word) if word == "message") {
            return Err(self.error("expected 'message' after check severity"));
        }
        self.advance();
        let TokenKind::Str(message) = self.peek() else {
            return Err(self.error("expected a string for the check message"));
        };
        let message = message.clone();
        if message.trim().is_empty() {
            return Err(self.error("check message must not be empty"));
        }
        self.advance();
        Ok(RelCheck { severity, message })
    }

    fn parse_query_decl(&mut self) -> Result<QueryDecl, ParseError> {
        let name = self.expect_ident("query declaration name")?.0;
        self.consume(TokenKind::OpenParen, "query parameter list '('")?;
        let params = self.parse_comma_separated(TokenKind::CloseParen, |p| {
            let name = p.expect_ident("query parameter name")?.0;
            p.consume(TokenKind::Colon, "query parameter ':'")?;
            let ty = p.parse_ty()?;
            Ok(QueryParam { name, ty })
        })?;
        self.consume(TokenKind::CloseParen, "query parameter list ')'")?;
        let mut seen = std::collections::BTreeSet::new();
        if !seen.insert(name.clone()) {
            return Err(self.error("duplicate query name"));
        }
        for param in &params {
            if !seen.insert(param.name.clone()) {
                return Err(self.error(format!("duplicate query parameter '{}'", param.name)));
            }
        }
        self.consume(TokenKind::Equals, "query declaration '='")?;
        self.consume(TokenKind::Select, "named query 'select'")?;
        let select = self.parse_expr()?;
        self.consume(TokenKind::From, "named query 'from'")?;
        let (from, cross_joins) = self.parse_rel_sources()?;
        let mut exists = None;
        let where_clause = if self.check(&TokenKind::Where) {
            self.advance();
            let filter = if self.starts_existence() {
                None
            } else {
                Some(self.parse_relational_filter(true)?)
            };
            if self.starts_existence_conjunct() {
                self.advance();
            }
            if self.starts_existence() {
                let negated = self.check(&TokenKind::Not);
                if negated {
                    self.advance();
                }
                self.consume(TokenKind::Exists, "correlated exists")?;
                let var = self.expect_ident("not-exists binding variable")?.0;
                self.consume(TokenKind::In, "not-exists 'in'")?;
                let relation = self.parse_qualified_name("not-exists relation name")?;
                self.consume(TokenKind::Where, "not-exists 'where'")?;
                let predicate = self.parse_relational_filter(false)?;
                exists = Some(RelExists {
                    negated,
                    binding: RelBinding { var, relation },
                    predicate,
                });
            }
            filter
        } else {
            None
        };
        let group_by = if self.check(&TokenKind::Group) {
            self.advance();
            self.consume(TokenKind::By, "group 'by'")?;
            let mut exprs = Vec::new();
            loop {
                exprs.push(self.parse_expr()?);
                if self.check(&TokenKind::Comma) {
                    self.advance();
                } else {
                    break;
                }
            }
            exprs
        } else {
            Vec::new()
        };
        let having = self.parse_having()?;
        let relation_bindings: std::collections::BTreeSet<&str> = from
            .iter()
            .map(|binding| binding.var.as_str())
            .chain(exists.iter().map(|anti| anti.binding.var.as_str()))
            .collect();
        for param in &params {
            if relation_bindings.contains(param.name.as_str()) {
                return Err(self.error(format!(
                    "query parameter '{}' shadows a relation binding",
                    param.name
                )));
            }
            if crate::ast::is_reserved_context_dimension_name(&param.name) {
                return Err(self.error(format!(
                    "query parameter '{}' uses a reserved host name",
                    param.name
                )));
            }
        }
        Ok(QueryDecl {
            name,
            params,
            query: RelQuery {
                union_keys: None,
                union_distinct: false,
                select,
                from,
                where_clause,
                exists,
                optional: None,
                otherwise: None,
                group_by,
                cross_joins,
                having,
                union_projections: Vec::new(),
                closure: None,
            },
        })
    }

    /// `use brix.soc` — a dotted or qualified package path.
    fn parse_use_path(&mut self) -> Result<String, ParseError> {
        if !matches!(
            self.peek(),
            TokenKind::Ident(_)
                | TokenKind::Key
                | TokenKind::Group
                | TokenKind::By
                | TokenKind::Rel
                | TokenKind::Select
                | TokenKind::Export
                | TokenKind::Per
        ) {
            return Err(self.error(format!("reserved keyword {:?} cannot be a module name; rename the module (for example 'match_module')", self.peek())));
        }
        let mut path = self.expect_ident("package name")?.0;
        while self.check(&TokenKind::Dot) || self.check(&TokenKind::ColonColon) {
            if self.check(&TokenKind::Dot) {
                self.advance();
                path.push('.');
            } else {
                self.advance();
                path.push_str("::");
            }
            path.push_str(&self.expect_ident("package path segment")?.0);
        }
        Ok(path)
    }

    fn parse_config_decl(&mut self) -> Result<ConfigDecl, ParseError> {
        let name = self.expect_ident("config declaration name")?.0;
        // `config List<T, U> = …`. Absent for an ordinary config.
        let mut params = Vec::new();
        if self.check(&TokenKind::Lt) {
            self.advance();
            loop {
                params.push(self.expect_ident("type parameter")?.0);
                if self.check(&TokenKind::Comma) {
                    self.advance();
                } else {
                    break;
                }
            }
            self.consume(TokenKind::Gt, "type parameter list '>'")?;
        }
        self.consume(TokenKind::Equals, "config declaration '='")?;
        if self.check(&TokenKind::OpenBrace) {
            self.advance();
            let fields =
                self.parse_comma_separated(TokenKind::CloseBrace, |p| p.parse_field_decl())?;
            self.consume(TokenKind::CloseBrace, "config record '}'")?;
            Ok(ConfigDecl {
                name,
                params,
                body: ConfigBody::Record(fields),
            })
        } else {
            let mut variants = Vec::new();
            loop {
                variants.push(self.parse_variant()?);
                if self.check(&TokenKind::Pipe) {
                    self.advance();
                } else {
                    break;
                }
            }
            Ok(ConfigDecl {
                name,
                params,
                body: ConfigBody::Sum(variants),
            })
        }
    }

    fn parse_field_decl(&mut self) -> Result<FieldDecl, ParseError> {
        let name = self.expect_field_name("field name")?;
        self.consume(TokenKind::Colon, "field ':'")?;
        let ty = self.parse_ty()?;
        Ok(FieldDecl { name, ty })
    }

    fn parse_variant(&mut self) -> Result<Variant, ParseError> {
        let name = self.expect_ident("variant name")?.0;
        let params = if self.check(&TokenKind::OpenParen) {
            self.advance();
            let params = self.parse_comma_separated(TokenKind::CloseParen, |p| p.parse_ty())?;
            self.consume(TokenKind::CloseParen, "variant closing ')'")?;
            params
        } else if self.check(&TokenKind::OpenBrace) {
            // A named-field variant. Desugared to one positional parameter of
            // anonymous record type — see `ast::Variant`.
            self.advance();
            let fields =
                self.parse_comma_separated(TokenKind::CloseBrace, |p| p.parse_field_decl())?;
            self.consume(TokenKind::CloseBrace, "variant closing '}'")?;
            vec![Ty::Record(fields)]
        } else {
            Vec::new()
        };
        Ok(Variant { name, params })
    }

    fn parse_regime_decl(&mut self) -> Result<RegimeDecl, ParseError> {
        let name = self.expect_ident("regime name")?.0;
        self.consume(TokenKind::OpenBrace, "regime '{'")?;
        let mut gens = Vec::new();
        while !self.check(&TokenKind::CloseBrace) && !self.is_at_end() {
            self.consume(TokenKind::Gen, "regime 'gen'")?;
            gens.push(self.parse_callable()?);
        }
        self.consume(TokenKind::CloseBrace, "regime '}'")?;
        Ok(RegimeDecl { name, gens })
    }

    fn parse_callable(&mut self) -> Result<Callable, ParseError> {
        let name = self.expect_ident("callable name")?.0;
        let type_params = self.parse_optional_type_params()?;
        self.consume(TokenKind::OpenParen, "callable '('")?;
        let params = self.parse_comma_separated(TokenKind::CloseParen, |p| p.parse_param())?;
        self.consume(TokenKind::CloseParen, "callable ')'")?;
        let ret = if self.at_return_arrow() {
            self.consume_return_arrow()?;
            Some(self.parse_ty()?)
        } else {
            None
        };
        let CallableContracts {
            requires,
            ensures,
            converts,
        } = self.parse_optional_contracts()?;
        self.consume(TokenKind::Equals, "callable '='")?;
        let body = self.parse_expr()?;
        Ok(Callable {
            name,
            params,
            ret,
            type_params,
            requires,
            ensures,
            converts,
            body,
            params_declared: true,
        })
    }

    /// `rule name[(deps...)] [: Ty] = body` (ADR-0038: the dependency list is
    /// optional — omitting it entirely means "infer from the body", distinct
    /// from an explicit empty `()`).
    fn parse_rule_decl(&mut self) -> Result<Callable, ParseError> {
        let name = self.expect_ident("rule declaration name")?.0;
        let (params, params_declared) = if self.check(&TokenKind::OpenParen) {
            self.advance();
            let params = self.parse_comma_separated(TokenKind::CloseParen, |p| p.parse_param())?;
            self.consume(TokenKind::CloseParen, "rule declaration ')'")?;
            (params, true)
        } else {
            (Vec::new(), false)
        };
        let ret = if self.at_return_arrow() {
            self.consume_return_arrow()?;
            Some(self.parse_ty()?)
        } else {
            None
        };
        let CallableContracts {
            requires,
            ensures,
            converts,
        } = self.parse_optional_contracts()?;
        self.consume(TokenKind::Equals, "rule declaration '='")?;
        let body = self.parse_expr()?;
        Ok(Callable {
            name,
            params,
            ret,
            type_params: Vec::new(),
            requires,
            ensures,
            converts,
            body,
            params_declared,
        })
    }

    /// `:` or `->` before a return type. `->` is two tokens (`-` then `>`).
    /// Existing signatures keep the colon form.
    fn at_return_arrow(&self) -> bool {
        self.check(&TokenKind::Colon)
            || (self.check(&TokenKind::Minus)
                && matches!(
                    self.tokens.get(self.pos + 1).map(|t| &t.kind),
                    Some(TokenKind::Gt)
                ))
    }

    fn consume_return_arrow(&mut self) -> Result<(), ParseError> {
        if self.check(&TokenKind::Colon) {
            self.advance();
            return Ok(());
        }
        self.consume(TokenKind::Minus, "return type '->'")?;
        self.consume(TokenKind::Gt, "return type '->'")?;
        Ok(())
    }

    /// `<A, B>` after a `newtype` or `fn` name. Absent when the next token is
    /// not `<`, so existing declarations are unchanged.
    fn parse_optional_type_params(&mut self) -> Result<Vec<String>, ParseError> {
        if !self.check(&TokenKind::Lt) {
            return Ok(Vec::new());
        }
        self.advance();
        let params = self.parse_comma_separated(TokenKind::Gt, |p| {
            p.expect_ident("type parameter").map(|(s, _)| s)
        })?;
        self.consume(TokenKind::Gt, "type parameter list '>'")?;
        Ok(params)
    }

    /// `requires E`, `ensures E`, and `converts RULE`, in any order, each at
    /// most once, between a signature and `=`. The words are contextual.
    fn parse_optional_contracts(&mut self) -> Result<CallableContracts, ParseError> {
        let mut requires = None;
        let mut ensures = None;
        let mut converts = None;
        loop {
            match self.peek() {
                TokenKind::Ident(s) if s == "requires" => {
                    if requires.is_some() {
                        return Err(self.error("duplicate 'requires'"));
                    }
                    self.advance();
                    requires = Some(self.parse_expr()?);
                }
                TokenKind::Ident(s) if s == "ensures" => {
                    if ensures.is_some() {
                        return Err(self.error("duplicate 'ensures'"));
                    }
                    self.advance();
                    ensures = Some(self.parse_expr()?);
                }
                TokenKind::Ident(s) if s == "converts" => {
                    if converts.is_some() {
                        return Err(self.error("duplicate 'converts'"));
                    }
                    self.advance();
                    converts = Some(self.expect_ident("conversion rule")?.0);
                }
                _ => break,
            }
        }
        Ok(CallableContracts {
            requires,
            ensures,
            converts,
        })
    }

    fn parse_newtype_decl(&mut self) -> Result<NewtypeDecl, ParseError> {
        let name = self.expect_ident("newtype name")?.0;
        let params = self.parse_optional_type_params()?;
        self.consume(TokenKind::Equals, "newtype '='")?;
        let repr = self.parse_ty()?;
        Ok(NewtypeDecl { name, params, repr })
    }

    fn parse_type_def(&mut self) -> Result<TypeDefDecl, ParseError> {
        let name = self.expect_ident("type name")?.0;
        let params = if self.check(&TokenKind::Lt) {
            self.advance();
            let params = self.parse_comma_separated(TokenKind::Gt, |p| p.parse_index_param())?;
            self.consume(TokenKind::Gt, "type parameter list '>'")?;
            params
        } else {
            Vec::new()
        };
        self.consume(TokenKind::Equals, "type '='")?;
        let body = self.parse_ty()?;
        Ok(TypeDefDecl { name, params, body })
    }

    fn parse_index_param(&mut self) -> Result<IndexParam, ParseError> {
        let name = self.expect_ident("index parameter")?.0;
        let sort = if self.check(&TokenKind::Colon) {
            self.advance();
            Some(self.parse_ty()?)
        } else {
            None
        };
        Ok(IndexParam { name, sort })
    }

    fn parse_param(&mut self) -> Result<Param, ParseError> {
        let name = self.expect_ident("parameter name")?.0;
        let ty = if self.check(&TokenKind::Colon) {
            self.advance();
            Some(self.parse_ty()?)
        } else {
            None
        };
        Ok(Param { name, ty })
    }

    fn parse_let_decl(&mut self) -> Result<LetDecl, ParseError> {
        let name = self.expect_ident("let variable name")?.0;
        let ty = if self.check(&TokenKind::Colon) {
            self.advance();
            Some(self.parse_ty()?)
        } else {
            None
        };
        let ty = if let Some(ty) = ty {
            if matches!(self.peek(), TokenKind::Ident(s) if s == "given") {
                self.advance();
                let mut assumptions = Vec::new();
                loop {
                    assumptions.push(self.expect_ident("assumption name")?.0);
                    if self.check(&TokenKind::Comma) {
                        self.advance();
                    } else {
                        break;
                    }
                }
                Some(Ty::Given {
                    inner: Box::new(ty),
                    assumptions,
                })
            } else {
                Some(ty)
            }
        } else {
            None
        };
        self.consume(TokenKind::Equals, "let declaration '='")?;
        let value = self.parse_expr()?;
        Ok(LetDecl { name, ty, value })
    }

    /// `propose NAME[(DEPS...)] priority UINT when GUARD = VALUE`, or the
    /// `otherwise` fallback sugar `propose NAME[(DEPS...)] otherwise = VALUE`
    /// (ADR-0038). The dependency list is optional, as for `rule`; omitting
    /// it means dependencies are inferred from the guard and value.
    fn parse_propose_decl(&mut self) -> Result<ProposeDecl, ParseError> {
        let name = self.expect_ident("propose candidate name")?.0;
        let (deps, deps_declared) = if self.check(&TokenKind::OpenParen) {
            self.advance();
            let deps = self.parse_comma_separated(TokenKind::CloseParen, |p| {
                p.expect_ident("candidate dependency").map(|(id, _)| id)
            })?;
            self.consume(TokenKind::CloseParen, "propose candidate dependencies ')'")?;
            (deps, true)
        } else {
            (Vec::new(), false)
        };
        if self.check(&TokenKind::Otherwise) {
            self.advance();
            self.consume(
                TokenKind::Equals,
                "propose declaration '=' after 'otherwise'",
            )?;
            let value = self.parse_expr()?;
            return Ok(ProposeDecl {
                name,
                deps,
                priority: u64::MAX,
                guard: Expr::Bool(true),
                value,
                deps_declared,
                otherwise: true,
            });
        }
        self.consume(TokenKind::Priority, "propose declaration 'priority'")?;
        let priority = self.parse_priority()?;
        self.consume(TokenKind::When, "propose declaration 'when'")?;
        let guard = self.parse_expr()?;
        self.consume(
            TokenKind::Equals,
            "propose declaration '=' between guard and value",
        )?;
        let value = self.parse_expr()?;
        Ok(ProposeDecl {
            name,
            deps,
            priority,
            guard,
            value,
            deps_declared,
            otherwise: false,
        })
    }

    fn parse_priority(&mut self) -> Result<u64, ParseError> {
        let tok = self.current().clone();
        match &tok.kind {
            TokenKind::Num(s) => match s.parse::<u64>() {
                Ok(val) => {
                    self.advance();
                    Ok(val)
                }
                Err(_) => Err(ParseError::at(
                    format!(
                        "Expected nonnegative unsigned integer for priority, found '{}'",
                        s
                    ),
                    tok.line,
                    tok.col,
                )),
            },
            other => Err(ParseError::at(
                format!(
                    "Expected nonnegative unsigned integer for priority, found {:?}",
                    other
                ),
                tok.line,
                tok.col,
            )),
        }
    }

    fn parse_commit_decl(&mut self) -> Result<CommitDecl, ParseError> {
        let name = self.expect_ident("commit declaration name")?.0;
        self.consume(TokenKind::From, "commit declaration 'from'")?;
        let lparen_tok = self
            .consume(TokenKind::OpenParen, "commit candidate list '('")?
            .clone();
        let candidates = self.parse_comma_separated(TokenKind::CloseParen, |p| {
            p.expect_ident("candidate identifier in commit")
                .map(|(id, _)| id)
        })?;
        self.consume(TokenKind::CloseParen, "commit candidate list ')'")?;
        if candidates.is_empty() {
            return Err(ParseError::at(
                "commit candidate list cannot be empty",
                lparen_tok.line,
                lparen_tok.col,
            ));
        }
        Ok(CommitDecl { name, candidates })
    }

    /// `decide NAME for BINDER in LIST_EXPR [per FIELD] { propose ... }`
    /// (ADR-0043; `per` added ADR-0046, decided 2026-10-04). `per` sits after
    /// the list expression and before the block's opening brace: that is the
    /// only position where it parses unambiguously, since `LIST_EXPR` is a
    /// full expression and `per` (a contextual identifier everywhere else,
    /// like `rel`/`select`/`export`) would otherwise be consumable as a
    /// trailing field access or call target inside the expression grammar.
    /// Anchoring it immediately before `{` — which already unambiguously ends
    /// `LIST_EXPR` — means the parser never has to guess whether a bare `per`
    /// token belongs to the expression or to this clause.
    fn parse_decide_decl(&mut self) -> Result<DecideDecl, ParseError> {
        let name = self.expect_ident("decide declaration name")?.0;
        self.consume(TokenKind::For, "decide declaration 'for'")?;
        let binder = self.expect_ident("decide declaration binder")?.0;
        self.consume(TokenKind::In, "decide declaration 'in'")?;
        let list = self.parse_expr()?;
        let per_fields = if self.check(&TokenKind::Per) {
            self.advance();
            let fields = if self.check(&TokenKind::OpenParen) {
                self.advance();
                let fields = self.parse_comma_separated(TokenKind::CloseParen, |p| {
                    p.expect_ident("decide declaration 'per' field")
                        .map(|(s, _)| s)
                })?;
                self.consume(TokenKind::CloseParen, "decide 'per' field list ')'")?;
                fields
            } else {
                vec![self.expect_ident("decide declaration 'per' field")?.0]
            };
            if fields.is_empty() {
                return Err(self.error("decide 'per' field list cannot be empty"));
            }
            fields
        } else {
            Vec::new()
        };
        let per = (per_fields.len() == 1).then(|| per_fields[0].clone());
        self.consume(TokenKind::OpenBrace, "decide block '{'")?;
        let mut proposals = Vec::new();
        while !self.check(&TokenKind::CloseBrace) && !self.is_at_end() {
            self.consume(TokenKind::Propose, "decide block 'propose'")?;
            proposals.push(self.parse_propose_decl()?);
        }
        self.consume(TokenKind::CloseBrace, "decide block '}'")?;
        Ok(DecideDecl {
            name,
            binder,
            list,
            per,
            per_fields,
            proposals,
        })
    }

    fn parse_input_decl(&mut self) -> Result<InputDecl, ParseError> {
        let name = self.expect_ident("input declaration name")?.0;
        self.consume(TokenKind::Colon, "input declaration ':'")?;
        let ty = self.parse_ty()?;
        // `List<T> max N` (ADR-0037). `max` is a contextual identifier here,
        // exactly as `proving`/`exhaustive` are contextual after a `match`:
        // it is not reserved anywhere else in the grammar.
        let list_max = if matches!(&ty, Ty::App(name, _) if name == "List") {
            match self.peek().clone() {
                TokenKind::Ident(id) if id == "max" => {
                    self.advance();
                    let tok = self.current().clone();
                    match &tok.kind {
                        TokenKind::Num(s) if !s.contains('.') => match s.parse::<u64>() {
                            Ok(v) => {
                                self.advance();
                                Some(v)
                            }
                            Err(_) => {
                                return Err(ParseError::at(
                                    format!(
                                        "expected nonnegative unsigned integer for 'max', found '{s}'"
                                    ),
                                    tok.line,
                                    tok.col,
                                ));
                            }
                        },
                        other => {
                            return Err(ParseError::at(
                                format!(
                                    "expected nonnegative unsigned integer after 'max', found {other:?}"
                                ),
                                tok.line,
                                tok.col,
                            ));
                        }
                    }
                }
                other => {
                    return Err(self.error(format!(
                        "expected 'max' bound after 'List<...>' input type, found {other:?}"
                    )));
                }
            }
        } else {
            None
        };
        Ok(InputDecl { name, ty, list_max })
    }

    fn parse_ty(&mut self) -> Result<Ty, ParseError> {
        let base_ty = if let TokenKind::Num(n) = self.peek().clone() {
            if n.contains('.') {
                return Err(
                    self.error("a type index must be an integer, not a decimal or float literal")
                );
            }
            self.advance();
            match n.parse::<i64>() {
                Ok(v) => Ty::Scalar(v),
                Err(_) => {
                    return Err(self.error(format!(
                        "type index '{n}' is outside the admitted integer range"
                    )));
                }
            }
        } else if self.check(&TokenKind::OpenBrace) {
            self.advance();
            // `{ x: Int | P }` is a refinement. `{ a: Int, b: Str }` stays a
            // record. The split is the token after the first field's type.
            let keyword_field = matches!(self.peek(), TokenKind::Audit | TokenKind::Rule);
            let first_name = self.expect_field_name("field or refinement binder")?;
            self.consume(TokenKind::Colon, "':' in type")?;
            let first_ty = self.parse_ty()?;
            if self.check(&TokenKind::Pipe) {
                if keyword_field {
                    return Err(self.error(format!(
                        "reserved word '{first_name}' cannot name a refinement binder"
                    )));
                }
                self.advance();
                let predicate = self.parse_expr()?;
                self.consume(TokenKind::CloseBrace, "refinement type '}'")?;
                Ty::Refine {
                    binder: first_name,
                    base: Box::new(first_ty),
                    predicate: Box::new(predicate),
                }
            } else {
                let mut fields = vec![FieldDecl {
                    name: first_name,
                    ty: first_ty,
                }];
                if self.check(&TokenKind::Comma) {
                    self.advance();
                    let rest = self
                        .parse_comma_separated(TokenKind::CloseBrace, |p| p.parse_field_decl())?;
                    fields.extend(rest);
                }
                self.consume(TokenKind::CloseBrace, "record type '}'")?;
                Ty::Record(fields)
            }
        } else {
            let name = self.parse_qualified_name("type name")?;
            // `List<Int>` — a parameterized config at an instantiation. The `<`
            // is unambiguous here because a type position has no comparison.
            if self.check(&TokenKind::Lt) {
                self.advance();
                let mut args = Vec::new();
                loop {
                    args.push(self.parse_ty()?);
                    if self.check(&TokenKind::Comma) {
                        self.advance();
                    } else {
                        break;
                    }
                }
                self.consume(TokenKind::Gt, "type argument list '>'")?;
                Ty::App(name, args)
            } else {
                Ty::Named(name)
            }
        };
        if self.check(&TokenKind::At) {
            self.advance();
            // Grade names are contextual: they are recognized here, in grade
            // position, and are ordinary identifiers everywhere else.
            let grade = match self.peek() {
                TokenKind::Ident(name) if name == "Derived" => {
                    self.advance();
                    Grade::Derived
                }
                TokenKind::Ident(name) if name == "Audited" => {
                    self.advance();
                    Grade::Audited
                }
                TokenKind::Ident(name) if name == "Proven" => {
                    self.advance();
                    Grade::Proven
                }
                other => {
                    return Err(self.error(format!(
                        "Expected grade after '@' (Derived, Audited, Proven), found {:?}",
                        other
                    )));
                }
            };
            Ok(Ty::Graded(Box::new(base_ty), grade))
        } else {
            Ok(base_ty)
        }
    }

    fn parse_expr(&mut self) -> Result<Expr, ParseError> {
        self.enter()?;
        let out = self.parse_expr_inner();
        self.leave();
        out
    }

    fn parse_expr_inner(&mut self) -> Result<Expr, ParseError> {
        let expr = self.parse_expr_bp()?;
        // `e: Ty` — the loosest-binding form. Every context that can follow a
        // complete expression with a `:` of its own consumes that `:` before
        // calling here (record and anonymous-record fields, binders), so a
        // `:` seen here is an ascription.
        if self.check(&TokenKind::Colon) {
            self.advance();
            let ty = self.parse_ty()?;
            return Ok(Expr::Ascribe {
                expr: Box::new(expr),
                ty: Box::new(ty),
            });
        }
        Ok(expr)
    }

    /// One call argument: either an ordinary expression, or a hygienic
    /// binder `ident => expr` (ADR-0037, ADR-0040). Lambdas are fold/filter/
    /// map syntax only — recognized here structurally, independent of the
    /// callee's name, and rejected at lowering wherever the callee is not one
    /// of the recognized builtin forms.
    fn parse_call_arg(&mut self) -> Result<Expr, ParseError> {
        if let TokenKind::Ident(name) = self.peek().clone() {
            if self.tokens.get(self.pos + 1).map(|t| &t.kind) == Some(&TokenKind::FatArrow) {
                self.advance(); // binder identifier
                self.advance(); // '=>'
                self.enter()?;
                let body = self.parse_expr_inner();
                self.leave();
                return Ok(Expr::Lambda {
                    param: name,
                    body: Box::new(body?),
                });
            }
        }
        self.parse_expr()
    }

    /// Precedence parsing for binary operators.
    ///
    /// Precedence levels (lowest to highest):
    /// 1. `then`, `and` (witness composition)
    /// 2. `||` (logical OR)
    /// 3. `&&` (logical AND)
    /// 4. `<`, `<=`, `>`, `>=`, `==`, `!=` (non-associative comparison)
    /// 5. `+`, `-` (additive)
    /// 6. `*`, `/` (multiplicative)
    ///
    /// Higher still, outside this ladder entirely, are the prefix operators
    /// (`!`, unary `-`, `prove`, `audit`) handled by [`Self::parse_expr_prefix`]
    /// before this function's loop ever runs, and postfix `.field` handled by
    /// [`Self::parse_expr_postfix`] before that. So `-a * b` is `(-a) * b`
    /// (unary minus binds tighter than every binary operator here), and `-a.field`
    /// is `-(a.field)` (postfix binds tighter than prefix).
    fn parse_expr_bp(&mut self) -> Result<Expr, ParseError> {
        self.parse_expr_bp_before_absence(false)
    }

    fn starts_existence_at(&self, index: usize) -> bool {
        match self.tokens.get(index).map(|token| &token.kind) {
            Some(TokenKind::Exists) => true,
            Some(TokenKind::Not) => self
                .tokens
                .get(index + 1)
                .is_some_and(|token| token.kind == TokenKind::Exists),
            _ => false,
        }
    }

    fn starts_existence(&self) -> bool {
        self.starts_existence_at(self.pos)
    }

    fn starts_existence_conjunct(&self) -> bool {
        matches!(self.peek(), TokenKind::AmpAmp | TokenKind::And)
            && self.starts_existence_at(self.pos + 1)
    }

    // A correlated absence predicate is a top-level query conjunct, not a
    // general expression. Nested expressions retain the ordinary grammar.
    fn parse_expr_bp_before_absence(&mut self, stop_at_absence: bool) -> Result<Expr, ParseError> {
        // The recursive Pratt form retained one parser frame per active
        // precedence level. A nested expression on the right of a match could
        // therefore consume many frames per charged depth level. Keep the
        // operator/value stacks explicit so stack use stays bounded by the
        // normal call structure while preserving the same binding powers.
        let mut values = vec![self.parse_expr_prefix()?];
        let mut operators: Vec<(u8, BinOp, bool)> = Vec::new();

        loop {
            if stop_at_absence && self.starts_existence_conjunct() {
                if operators
                    .iter()
                    .any(|(_, op, _)| matches!(op, BinOp::OrOr | BinOp::Then | BinOp::And))
                {
                    return Err(self.error(
                        "exists must be a top-level conjunct; parenthesize the preceding filter",
                    ));
                }
                break;
            }
            let (binding_power, op, is_comparison) = match self.peek() {
                TokenKind::Then => (1, BinOp::Then, false),
                TokenKind::And if self.relational_filter => (5, BinOp::AndAnd, false),
                TokenKind::And => (1, BinOp::And, false),
                TokenKind::Ident(word) if self.relational_filter && word == "or" => {
                    (3, BinOp::OrOr, false)
                }
                TokenKind::PipePipe => (3, BinOp::OrOr, false),
                TokenKind::AmpAmp => (5, BinOp::AndAnd, false),
                TokenKind::Lt => (7, BinOp::Lt, true),
                TokenKind::Le => (7, BinOp::Le, true),
                TokenKind::Gt => (7, BinOp::Gt, true),
                TokenKind::Ge => (7, BinOp::Ge, true),
                TokenKind::EqEq => (7, BinOp::Eq, true),
                TokenKind::Ne => (7, BinOp::Ne, true),
                TokenKind::In => (7, BinOp::In, true),
                TokenKind::Plus => (9, BinOp::Add, false),
                TokenKind::Minus => (9, BinOp::Sub, false),
                TokenKind::Star => (11, BinOp::Mul, false),
                TokenKind::Slash => (11, BinOp::Div, false),
                _ => break,
            };

            if is_comparison
                && operators
                    .iter()
                    .any(|(bp, _, was_comparison)| *bp == binding_power && *was_comparison)
            {
                return Err(self.error("comparison operators do not chain; parenthesise instead"));
            }

            while operators
                .last()
                .is_some_and(|(bp, _, _)| *bp >= binding_power)
            {
                Self::reduce_binary(&mut values, &mut operators);
            }

            self.advance();
            operators.push((binding_power, op, is_comparison));
            values.push(self.parse_expr_prefix()?);
        }

        while !operators.is_empty() {
            Self::reduce_binary(&mut values, &mut operators);
        }
        Ok(values.pop().expect("an expression starts with one operand"))
    }

    fn reduce_binary(values: &mut Vec<Expr>, operators: &mut Vec<(u8, BinOp, bool)>) {
        let (_, op, _) = operators.pop().expect("an operator is pending");
        let rhs = values.pop().expect("an operator has a right operand");
        let lhs = values.pop().expect("an operator has a left operand");
        values.push(Expr::Bin {
            op,
            lhs: Box::new(lhs),
            rhs: Box::new(rhs),
        });
    }

    /// Operand of a self-recursive prefix operator (`!`, unary `-`, `prove`,
    /// `audit`).
    ///
    /// These arms recurse into [`Self::parse_expr_prefix`] directly rather than
    /// going back through [`Self::parse_expr`], so without this they descend
    /// **uncharged**: `!!!!…true` is one expression at depth 1 and one stack
    /// frame per `!`. That contradicts `ParseLimits::max_nesting_depth`, whose
    /// whole contract is that a deep input is "refused before descending, so
    /// the stack is never at risk" (ADR-0022 D6). Charging here restores it.
    ///
    /// Unary minus takes this path only for its general `0 - e` desugaring
    /// (`-a`, `-(e)`, …); the numeral-folding shortcut for `-<digits>` returns
    /// straight out of [`Self::parse_expr_prefix`] without recursing at all,
    /// so it needs no charge — see the `Minus` arm there.
    fn parse_prefix_operand(&mut self) -> Result<Expr, ParseError> {
        self.enter()?;
        let out = self.parse_expr_prefix();
        self.leave();
        out
    }

    fn parse_relational_filter(&mut self, stop_at_existence: bool) -> Result<Expr, ParseError> {
        self.enter()?;
        let previous = std::mem::replace(&mut self.relational_filter, true);
        let filter = self.parse_expr_bp_before_absence(stop_at_existence);
        self.relational_filter = previous;
        self.leave();
        filter
    }

    fn parse_expr_prefix(&mut self) -> Result<Expr, ParseError> {
        match self.peek() {
            TokenKind::Not if self.relational_filter => {
                self.advance();
                let inner = self.parse_prefix_operand()?;
                Ok(Expr::Not(Box::new(inner)))
            }
            TokenKind::Bang => {
                self.advance();
                let inner = self.parse_prefix_operand()?;
                Ok(Expr::Not(Box::new(inner)))
            }
            TokenKind::Minus => {
                self.advance();
                // A numeral immediately following `-` folds into a negative
                // numeric literal rather than desugaring to `0 - n`. This is
                // not merely cosmetic: `i64::MIN` (`-9223372036854775808`) has
                // no positive counterpart representable in `i64`, so `0 -
                // 9223372036854775808` can never be built (the positive
                // magnitude alone already overflows `i64::MAX` and would fall
                // through to a float literal). Folding the sign directly into
                // the literal text lets `s.parse::<i64>()` succeed on the
                // *negative* string, which is the only representable form.
                if let TokenKind::Num(n) = self.peek().clone() {
                    self.advance();
                    return Ok(Expr::Num(format!("-{n}")));
                }
                // Every other operand (`-a`, `-a.field`, `-f(x)`, `-(e)`, a
                // nested `--e`, …) desugars to `0 - e`, which is exactly
                // `BinOp::Sub` and therefore needs no new AST or `L3ExprV2`
                // variant, no new `encode_expr_v2` ordinal, and gets checked
                // (never wrapping) overflow for free from the existing
                // `Arith` evaluation path. The operand is parsed through
                // `parse_prefix_operand`, not `parse_expr`, so a chain of
                // unary minuses is charged against `max_nesting_depth` exactly
                // like `!`/`prove`/`audit` — see that function's doc comment.
                let inner = self.parse_prefix_operand()?;
                Ok(Expr::Bin {
                    op: BinOp::Sub,
                    lhs: Box::new(Expr::Num("0".to_string())),
                    rhs: Box::new(inner),
                })
            }
            TokenKind::Prove => {
                self.advance();
                let inner = self.parse_prefix_operand()?;
                Ok(Expr::Prove(Box::new(inner)))
            }
            TokenKind::Audit => {
                self.advance();
                let inner = self.parse_prefix_operand()?;
                Ok(Expr::Audit(Box::new(inner)))
            }
            TokenKind::Why => {
                self.advance();
                self.consume(TokenKind::OpenParen, "why argument '('")?;
                let inner = self.parse_expr()?;
                self.consume(TokenKind::CloseParen, "why argument ')'")?;
                Ok(Expr::Why(Box::new(inner)))
            }
            _ => self.parse_expr_postfix(),
        }
    }

    fn parse_expr_postfix(&mut self) -> Result<Expr, ParseError> {
        let mut expr = self.parse_expr_primary()?;
        loop {
            if self.check(&TokenKind::Dot) {
                self.advance();
                let field_name = self.expect_field_name("field access after '.'")?;
                if field_name == "take" && self.check(&TokenKind::OpenParen) {
                    self.advance();
                    let limit = self.parse_expr()?;
                    self.consume(TokenKind::CloseParen, "')' after collect take limit")?;
                    expr = Expr::CollectTake {
                        collection: Box::new(expr),
                        limit: Box::new(limit),
                    };
                } else {
                    expr = Expr::Field(Box::new(expr), field_name);
                }
            } else {
                break;
            }
        }
        Ok(expr)
    }

    fn parse_expr_primary(&mut self) -> Result<Expr, ParseError> {
        match self.peek().clone() {
            TokenKind::Num(n) => {
                self.advance();
                Ok(Expr::Num(n))
            }
            TokenKind::Str(s) => {
                self.advance();
                Ok(Expr::Str(s))
            }
            TokenKind::True => {
                self.advance();
                Ok(Expr::Bool(true))
            }
            TokenKind::False => {
                self.advance();
                Ok(Expr::Bool(false))
            }
            TokenKind::Match => self.parse_match_expr(),
            TokenKind::OpenParen => self.parse_grouped_expr(),
            TokenKind::OpenBracket => self.parse_list_expr(),
            TokenKind::For => self.parse_comprehension_expr(),
            TokenKind::Ident(id) => self.parse_ident_expr(id),
            TokenKind::Key => self.parse_ident_expr("key".to_string()),
            TokenKind::Group => self.parse_ident_expr("group".to_string()),
            TokenKind::By => self.parse_ident_expr("by".to_string()),
            TokenKind::Rel => self.parse_ident_expr("rel".to_string()),
            TokenKind::Select => self.parse_ident_expr("select".to_string()),
            TokenKind::Export => self.parse_ident_expr("export".to_string()),
            TokenKind::Per => self.parse_ident_expr("per".to_string()),
            TokenKind::OpenBrace => self.parse_anon_record_expr(),
            other => Err(self.error(format!("Unexpected token {:?} in expression", other))),
        }
    }

    #[inline(never)]
    fn parse_anon_record_expr(&mut self) -> Result<Expr, ParseError> {
        self.advance();
        let fields = self.parse_comma_separated(TokenKind::CloseBrace, |p| {
            let fname = p.expect_field_name("anonymous record field name")?;
            p.consume(TokenKind::Colon, "':' in anonymous record")?;
            let fexpr = p.parse_expr()?;
            Ok((fname, fexpr))
        })?;
        self.consume(TokenKind::CloseBrace, "anonymous record '}'")?;
        Ok(Expr::AnonRecord(fields))
    }

    // Recursive primary-expression alternatives have separate frames so the
    // dispatch frame does not retain storage for every branch (notably the
    // vectors and nested Expr results built by match, list, comprehension,
    // record, and call expressions).
    #[inline(never)]
    fn parse_match_expr(&mut self) -> Result<Expr, ParseError> {
        self.advance();
        let scrutinee = Box::new(self.parse_expr()?);
        self.consume(TokenKind::OpenBrace, "match body '{'")?;
        let mut arms = Vec::new();
        while !self.check(&TokenKind::CloseBrace) && !self.is_at_end() {
            arms.push(self.parse_match_arm()?);
        }
        self.consume(TokenKind::CloseBrace, "match body '}'")?;
        let proving_exhaustive = self.parse_optional_proving_exhaustive()?;
        Ok(Expr::Match {
            scrutinee,
            arms,
            proving_exhaustive,
        })
    }

    #[inline(never)]
    fn parse_grouped_expr(&mut self) -> Result<Expr, ParseError> {
        self.advance();
        let expr = self.parse_expr()?;
        self.consume(TokenKind::CloseParen, "grouped expression ')'")?;
        Ok(expr)
    }

    #[inline(never)]
    fn parse_list_expr(&mut self) -> Result<Expr, ParseError> {
        self.advance();
        let elems = self.parse_comma_separated(TokenKind::CloseBracket, |p| p.parse_expr())?;
        self.consume(TokenKind::CloseBracket, "list literal ']'")?;
        Ok(Expr::ListLit(elems))
    }

    #[inline(never)]
    fn parse_comprehension_expr(&mut self) -> Result<Expr, ParseError> {
        self.advance();
        let mut generators = Vec::new();
        loop {
            let binder = self.expect_ident("comprehension generator binder")?.0;
            self.consume(TokenKind::In, "comprehension generator 'in'")?;
            let source = self.parse_expr()?;
            generators.push((binder, source));
            if self.check(&TokenKind::Comma) {
                self.advance();
                continue;
            }
            break;
        }
        let where_clause = if self.check(&TokenKind::Where) {
            self.advance();
            Some(Box::new(self.parse_expr()?))
        } else {
            None
        };
        self.consume(TokenKind::Yield, "comprehension 'yield'")?;
        let yield_expr = Box::new(self.parse_expr()?);
        Ok(Expr::Comprehension {
            generators,
            where_clause,
            yield_expr,
        })
    }

    #[inline(never)]
    fn parse_ident_expr(&mut self, first_id: String) -> Result<Expr, ParseError> {
        let is_record = self.is_record_literal_ahead();
        let mut id = first_id;
        self.advance();
        while self.check(&TokenKind::ColonColon) {
            self.advance();
            let seg = self.expect_ident("path segment")?.0;
            id.push_str("::");
            id.push_str(&seg);
        }
        if id == "validate" && self.check(&TokenKind::Lt) {
            self.advance();
            let ty = self.parse_ty()?;
            self.consume(TokenKind::Gt, "validate type argument '>'")?;
            self.consume(TokenKind::OpenParen, "validate argument '('")?;
            let arg = self.parse_expr()?;
            self.consume(TokenKind::CloseParen, "validate argument ')'")?;
            return Ok(Expr::Validate {
                ty: Box::new(ty),
                arg: Box::new(arg),
            });
        }
        if is_record {
            self.advance(); // consume '{'
            let fields = self.parse_comma_separated(TokenKind::CloseBrace, |p| {
                let fname = p.expect_field_name("record field name")?;
                p.consume(TokenKind::Colon, "':' in record literal")?;
                let fexpr = p.parse_expr()?;
                Ok((fname, fexpr))
            })?;
            self.consume(TokenKind::CloseBrace, "record literal '}'")?;
            Ok(Expr::Record { config: id, fields })
        } else if self.check(&TokenKind::OpenParen) {
            self.advance();
            let args = self.parse_comma_separated(TokenKind::CloseParen, |p| p.parse_call_arg())?;
            self.consume(TokenKind::CloseParen, "function call ')'")?;
            Ok(Expr::Call { func: id, args })
        } else {
            Ok(Expr::Var(id))
        }
    }

    /// Optionally consume a trailing `proving exhaustive` after a match
    /// block's closing `}`. `proving`/`exhaustive` are contextual — plain
    /// identifiers everywhere else — so this only looks for them in this
    /// specific post-match position and never reserves the words.
    fn parse_optional_proving_exhaustive(&mut self) -> Result<bool, ParseError> {
        let is_proving = matches!(self.peek(), TokenKind::Ident(id) if id == "proving");
        if !is_proving {
            return Ok(false);
        }
        self.advance();
        match self.peek() {
            TokenKind::Ident(id) if id == "exhaustive" => {
                self.advance();
                Ok(true)
            }
            other => Err(self.error(format!(
                "Expected 'exhaustive' after 'proving', found {:?}",
                other
            ))),
        }
    }

    fn parse_match_arm(&mut self) -> Result<MatchArm, ParseError> {
        let pattern = self.parse_pattern()?;
        self.consume(TokenKind::FatArrow, "'=>' in match arm")?;
        let body = self.parse_expr()?;
        Ok(MatchArm { pattern, body })
    }

    fn parse_pattern(&mut self) -> Result<Pattern, ParseError> {
        if self.check(&TokenKind::Underscore) {
            self.advance();
            return Ok(Pattern::Wildcard);
        }

        // `true`/`false` are the two nullary constructors of `Bool`, so they
        // pattern-match through the ordinary constructor path. They are
        // keywords rather than identifiers, so they need naming here — but
        // they carry no special pattern kind, which is what lets a boolean
        // match be coverage-certified like any other sum.
        for (tok, name) in [(TokenKind::True, "true"), (TokenKind::False, "false")] {
            if self.check(&tok) {
                self.advance();
                return Ok(Pattern::Ctor {
                    name: name.to_string(),
                    args: vec![],
                });
            }
        }

        let (mut name, _) = self.expect_ident("pattern")?;
        while self.check(&TokenKind::ColonColon) {
            self.advance();
            let (seg, _) = self.expect_ident("pattern path segment")?;
            name.push_str("::");
            name.push_str(&seg);
        }
        let last_segment = name.rsplit_once("::").map(|(_, s)| s).unwrap_or(&name);
        let is_capitalized = last_segment
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_uppercase());

        if self.check(&TokenKind::OpenParen) {
            self.advance();
            let args = self.parse_comma_separated(TokenKind::CloseParen, |p| p.parse_pattern())?;
            self.consume(TokenKind::CloseParen, "pattern ')'")?;
            Ok(Pattern::Ctor { name, args })
        } else if is_capitalized {
            Ok(Pattern::Ctor { name, args: vec![] })
        } else {
            Ok(Pattern::Var(name))
        }
    }
}
