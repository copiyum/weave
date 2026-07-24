use crate::error::{ModelError, ModelErrorKind};

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ParsedModel {
    pub(crate) version: u32,
    pub(crate) name: String,
    pub(crate) contexts: Vec<ParsedContext>,
    pub(crate) conditions: Vec<ParsedCondition>,
    pub(crate) types: Vec<ParsedType>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ParsedContext {
    pub(crate) name: String,
    pub(crate) fields: Vec<ParsedContextField>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ParsedContextField {
    pub(crate) name: String,
    pub(crate) kind: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ParsedCondition {
    pub(crate) name: String,
    pub(crate) context: String,
    pub(crate) field: String,
    pub(crate) expected: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ParsedType {
    pub(crate) name: String,
    pub(crate) relations: Vec<ParsedRelation>,
    pub(crate) permissions: Vec<ParsedPermission>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ParsedRelation {
    pub(crate) name: String,
    pub(crate) subjects: Vec<ParsedSubjectType>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ParsedSubjectType {
    pub(crate) kind: String,
    pub(crate) relation: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ParsedPermission {
    pub(crate) name: String,
    pub(crate) expression: ParsedExpression,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ParsedExpression {
    Reference(String),
    ConditionCall { name: String, argument: String },
    Traverse { relation: String, target: String },
    Union(Box<Self>, Box<Self>),
    Intersection(Box<Self>, Box<Self>),
    Exclusion(Box<Self>, Box<Self>),
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum TokenKind {
    Identifier(String),
    LeftBrace,
    RightBrace,
    LeftParen,
    RightParen,
    Colon,
    Hash,
    Pipe,
    Ampersand,
    Minus,
    Arrow,
    Equals,
    EqualEqual,
    Dot,
    End,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Token {
    kind: TokenKind,
    line: usize,
    column: usize,
}

pub(crate) fn parse(source: &str) -> Result<ParsedModel, ModelError> {
    Parser::new(tokenize(source)?).parse_model()
}

fn tokenize(source: &str) -> Result<Vec<Token>, ModelError> {
    let mut tokens = Vec::new();
    let mut chars = source.chars().peekable();
    let mut line = 1;
    let mut column = 1;

    while let Some(character) = chars.next() {
        let token_line = line;
        let token_column = column;

        match character {
            '\n' => {
                line += 1;
                column = 1;
            }
            value if value.is_whitespace() => {}
            '/' if chars.peek() == Some(&'/') => {
                chars.next();
                column += 2;
                for comment_character in chars.by_ref() {
                    if comment_character == '\n' {
                        line += 1;
                        column = 1;
                        break;
                    }
                    column += 1;
                }
                continue;
            }
            '{' => push_token(&mut tokens, TokenKind::LeftBrace, token_line, token_column),
            '}' => push_token(&mut tokens, TokenKind::RightBrace, token_line, token_column),
            '(' => push_token(&mut tokens, TokenKind::LeftParen, token_line, token_column),
            ')' => push_token(&mut tokens, TokenKind::RightParen, token_line, token_column),
            ':' => push_token(&mut tokens, TokenKind::Colon, token_line, token_column),
            '#' => push_token(&mut tokens, TokenKind::Hash, token_line, token_column),
            '|' => push_token(&mut tokens, TokenKind::Pipe, token_line, token_column),
            '&' => push_token(&mut tokens, TokenKind::Ampersand, token_line, token_column),
            '=' if chars.peek() == Some(&'=') => {
                chars.next();
                column += 1;
                push_token(&mut tokens, TokenKind::EqualEqual, token_line, token_column);
            }
            '=' => push_token(&mut tokens, TokenKind::Equals, token_line, token_column),
            '.' => push_token(&mut tokens, TokenKind::Dot, token_line, token_column),
            '-' if chars.peek() == Some(&'>') => {
                chars.next();
                column += 1;
                push_token(&mut tokens, TokenKind::Arrow, token_line, token_column);
            }
            '-' => push_token(&mut tokens, TokenKind::Minus, token_line, token_column),
            value if value.is_ascii_alphabetic() || value == '_' => {
                let mut identifier = String::from(value);
                while let Some(next) = chars.peek() {
                    if next.is_ascii_alphanumeric() || *next == '_' {
                        identifier.push(*next);
                        chars.next();
                        column += 1;
                    } else {
                        break;
                    }
                }
                push_token(
                    &mut tokens,
                    TokenKind::Identifier(identifier),
                    token_line,
                    token_column,
                );
            }
            unexpected => {
                return Err(ModelError::new(
                    ModelErrorKind::Syntax,
                    format!("unexpected character `{unexpected}`"),
                    token_line,
                    token_column,
                ));
            }
        }

        if character != '\n' {
            column += 1;
        }
    }

    tokens.push(Token {
        kind: TokenKind::End,
        line,
        column,
    });
    Ok(tokens)
}

fn push_token(tokens: &mut Vec<Token>, kind: TokenKind, line: usize, column: usize) {
    tokens.push(Token { kind, line, column });
}

struct Parser {
    tokens: Vec<Token>,
    position: usize,
}

impl Parser {
    fn new(tokens: Vec<Token>) -> Self {
        Self {
            tokens,
            position: 0,
        }
    }

    fn parse_model(mut self) -> Result<ParsedModel, ModelError> {
        let version = if self.at_word("schema") {
            self.expect_word("schema")?;
            let version = self.take_identifier("schema version")?;
            if version != "v1" {
                return Err(self.error("unsupported schema version; expected `v1`"));
            }
            1
        } else {
            1
        };
        self.expect_word("model")?;
        let name = self.take_identifier("model name")?;
        let mut contexts = Vec::new();
        let mut conditions = Vec::new();
        let mut types = Vec::new();

        while !self.at(&TokenKind::End) {
            if self.at_word("context") {
                contexts.push(self.parse_context()?);
            } else if self.at_word("condition") {
                conditions.push(self.parse_condition()?);
            } else if self.at_word("type") {
                types.push(self.parse_type()?);
            } else {
                return Err(self.error("expected `context`, `condition`, or `type`"));
            }
        }

        if types.is_empty() {
            return Err(self.error("a model must declare at least one type"));
        }

        Ok(ParsedModel {
            version,
            name,
            contexts,
            conditions,
            types,
        })
    }

    fn parse_context(&mut self) -> Result<ParsedContext, ModelError> {
        self.expect_word("context")?;
        let name = self.take_identifier("context name")?;
        self.expect(TokenKind::LeftBrace, "`{` after context name")?;
        let mut fields = Vec::new();
        while !self.consume(&TokenKind::RightBrace) {
            if self.at(&TokenKind::End) {
                return Err(self.error("unterminated context body"));
            }
            let field_name = self.take_identifier("context field name")?;
            self.expect(TokenKind::Colon, "`:` after context field name")?;
            let kind = self.take_identifier("context field type")?;
            fields.push(ParsedContextField {
                name: field_name,
                kind,
            });
        }
        Ok(ParsedContext { name, fields })
    }

    fn parse_condition(&mut self) -> Result<ParsedCondition, ModelError> {
        self.expect_word("condition")?;
        let name = self.take_identifier("condition name")?;
        self.expect(TokenKind::LeftParen, "`(` after condition name")?;
        let parameter = self.take_identifier("condition parameter")?;
        self.expect(TokenKind::Colon, "`:` after condition parameter")?;
        let context = self.take_identifier("condition context type")?;
        self.expect(TokenKind::RightParen, "`)` after condition parameter")?;
        self.expect(TokenKind::Equals, "`=` before condition expression")?;
        let expression_parameter = self.take_identifier("condition parameter reference")?;
        if expression_parameter != parameter {
            return Err(self.error(format!(
                "condition expression must reference parameter `{parameter}`"
            )));
        }
        self.expect(TokenKind::Dot, "`.` before context field")?;
        let field = self.take_identifier("condition context field")?;
        self.expect(TokenKind::EqualEqual, "`==` in condition expression")?;
        let expected = if self.at_word("true") {
            self.position += 1;
            true
        } else if self.at_word("false") {
            self.position += 1;
            false
        } else {
            return Err(self.error("expected boolean condition literal"));
        };
        Ok(ParsedCondition {
            name,
            context,
            field,
            expected,
        })
    }

    fn parse_type(&mut self) -> Result<ParsedType, ModelError> {
        self.expect_word("type")?;
        let name = self.take_identifier("type name")?;
        let mut relations = Vec::new();
        let mut permissions = Vec::new();

        if !self.consume(&TokenKind::LeftBrace) {
            return Ok(ParsedType {
                name,
                relations,
                permissions,
            });
        }

        while !self.consume(&TokenKind::RightBrace) {
            if self.at(&TokenKind::End) {
                return Err(self.error("unterminated type body"));
            }

            if self.at_word("relation") {
                relations.push(self.parse_relation()?);
            } else if self.at_word("permission") {
                permissions.push(self.parse_permission()?);
            } else {
                return Err(self.error("expected `relation`, `permission`, or `}`"));
            }
        }

        Ok(ParsedType {
            name,
            relations,
            permissions,
        })
    }

    fn parse_relation(&mut self) -> Result<ParsedRelation, ModelError> {
        self.expect_word("relation")?;
        let name = self.take_identifier("relation name")?;
        self.expect(TokenKind::Colon, "`:` after relation name")?;
        let mut subjects = vec![self.parse_subject_type()?];

        while self.consume(&TokenKind::Pipe) {
            subjects.push(self.parse_subject_type()?);
        }

        Ok(ParsedRelation { name, subjects })
    }

    fn parse_subject_type(&mut self) -> Result<ParsedSubjectType, ModelError> {
        let kind = self.take_identifier("subject type")?;
        let relation = if self.consume(&TokenKind::Hash) {
            Some(self.take_identifier("subject-set relation")?)
        } else {
            None
        };
        Ok(ParsedSubjectType { kind, relation })
    }

    fn parse_permission(&mut self) -> Result<ParsedPermission, ModelError> {
        self.expect_word("permission")?;
        let name = self.take_identifier("permission name")?;
        self.expect(TokenKind::Equals, "`=` after permission name")?;
        let expression = self.parse_union_or_exclusion()?;
        Ok(ParsedPermission { name, expression })
    }

    fn parse_union_or_exclusion(&mut self) -> Result<ParsedExpression, ModelError> {
        let mut expression = self.parse_intersection()?;
        loop {
            if self.consume(&TokenKind::Pipe) {
                let right = self.parse_intersection()?;
                expression = ParsedExpression::Union(Box::new(expression), Box::new(right));
            } else if self.consume(&TokenKind::Minus) {
                let right = self.parse_intersection()?;
                expression = ParsedExpression::Exclusion(Box::new(expression), Box::new(right));
            } else {
                return Ok(expression);
            }
        }
    }

    fn parse_intersection(&mut self) -> Result<ParsedExpression, ModelError> {
        let mut expression = self.parse_primary()?;
        while self.consume(&TokenKind::Ampersand) {
            let right = self.parse_primary()?;
            expression = ParsedExpression::Intersection(Box::new(expression), Box::new(right));
        }
        Ok(expression)
    }

    fn parse_primary(&mut self) -> Result<ParsedExpression, ModelError> {
        if self.consume(&TokenKind::LeftParen) {
            let expression = self.parse_union_or_exclusion()?;
            self.expect(TokenKind::RightParen, "`)` after expression")?;
            return Ok(expression);
        }

        let reference = self.take_identifier("relation or permission reference")?;
        if self.consume(&TokenKind::LeftParen) {
            let argument = self.take_identifier("condition argument")?;
            self.expect(TokenKind::RightParen, "`)` after condition argument")?;
            Ok(ParsedExpression::ConditionCall {
                name: reference,
                argument,
            })
        } else if self.consume(&TokenKind::Arrow) {
            let target = self.take_identifier("traversal target")?;
            Ok(ParsedExpression::Traverse {
                relation: reference,
                target,
            })
        } else {
            Ok(ParsedExpression::Reference(reference))
        }
    }

    fn expect_word(&mut self, expected: &str) -> Result<(), ModelError> {
        if self.at_word(expected) {
            self.position += 1;
            Ok(())
        } else {
            Err(self.error(format!("expected `{expected}`")))
        }
    }

    fn take_identifier(&mut self, description: &str) -> Result<String, ModelError> {
        let token = self.current();
        if let TokenKind::Identifier(identifier) = &token.kind {
            let identifier = identifier.clone();
            self.position += 1;
            Ok(identifier)
        } else {
            Err(self.error(format!("expected {description}")))
        }
    }

    fn expect(&mut self, expected: TokenKind, description: &str) -> Result<(), ModelError> {
        if self.consume(&expected) {
            Ok(())
        } else {
            Err(self.error(format!("expected {description}")))
        }
    }

    fn consume(&mut self, expected: &TokenKind) -> bool {
        if self.at(expected) {
            self.position += 1;
            true
        } else {
            false
        }
    }

    fn at(&self, expected: &TokenKind) -> bool {
        &self.current().kind == expected
    }

    fn at_word(&self, expected: &str) -> bool {
        matches!(&self.current().kind, TokenKind::Identifier(actual) if actual == expected)
    }

    fn current(&self) -> &Token {
        &self.tokens[self.position]
    }

    fn error(&self, message: impl Into<String>) -> ModelError {
        let token = self.current();
        ModelError::new(ModelErrorKind::Syntax, message, token.line, token.column)
    }
}
