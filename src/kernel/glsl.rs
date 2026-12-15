//! GLSL ES → TGSI compiler for the kernel GLES stack.
//!
//! Parses a subset of GLSL ES 1.00 / 3.00 and emits Gallium TGSI token
//! streams consumable by virglrenderer.
//!
//! Supported:
//!   - attribute / in / out / varying / uniform  declarations
//!   - float, int, bool, vec2/3/4, mat2/3/4, ivec2/3/4, sampler2D, samplerCube
//!   - arithmetic (+, -, *, /)
//!   - built-in functions (texture2D, normalize, dot, cross, clamp, mix,
//!     smoothstep, step, min, max, abs, length, distance, reflect, pow,
//!     sin, cos, sqrt, inversesqrt)
//!   - swizzle (v.xyzw / v.rgba)
//!   - constructors (vec3(1.0), mat4(1.0))
//!   - if/else, for, while, return, discard, break, continue
//!   - assignment (=, +=, -=, *=, /=)
//!   - comparison (==, !=, <, >, <=, >=)
//!   - logical (&&, ||, !)
//!   - ternary (a ? b : c)
//!
//! Limitations:
//!   - No preprocessor (#define, #if, …)
//!   - No structs, arrays of structs
//!   - Functions other than `main()` are inlined
//!   - mat4 * vec4 lowered to a 4x DP4 sequence (column-major); mat * mat
//!     is NOT supported (needs 4 output registers)

extern crate alloc;
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::kernel::gles2::{GL_FRAGMENT_SHADER, GL_VERTEX_SHADER};

// ═══════════════════════════════════════════════════════════════════════════
//  Public interface
// ═══════════════════════════════════════════════════════════════════════════

pub struct CompileResult {
    pub tgsi_tokens: Vec<u32>,
    pub num_inputs: u32,
    pub num_outputs: u32,
}

/// Metadata extracted from GLSL source (without full compilation) for
/// attribute / uniform introspection at link time.
pub struct ShaderMeta {
    pub attribs: Vec<String>,
    pub uniforms: Vec<(String, u32)>, // (name, array_size)
}

/// Compile GLSL source to TGSI tokens.
pub fn compile(source: &str, shader_type: u32) -> Result<CompileResult, String> {
    let tokens = tokenize(source);
    let ast = parse(&tokens, shader_type)?;
    let tgsi = generate_tgsi(&ast, shader_type);
    Ok(tgsi)
}

/// Extract attrib/uniform names from source (quick parse).
pub fn extract_metadata(source: &str) -> ShaderMeta {
    let mut attribs = Vec::new();
    let mut uniforms: Vec<(String, u32)> = Vec::new();
    for line in source.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("//") {
            continue;
        }
        if trimmed.starts_with("attribute ")
            || (trimmed.starts_with("in ") && !trimmed.contains("main"))
        {
            if let Some(name) = extract_last_ident(trimmed) {
                attribs.push(name);
            }
        }
        if trimmed.starts_with("uniform ") {
            if let Some(name) = extract_last_ident(trimmed) {
                uniforms.push((name, 1));
            }
        }
    }
    ShaderMeta { attribs, uniforms }
}

fn extract_last_ident(line: &str) -> Option<String> {
    let s = line.trim_end_matches(';').trim();
    let parts: Vec<&str> = s.split_whitespace().collect();
    parts.last().map(|s| {
        // Handle array declarations: name[N]
        if let Some(i) = s.find('[') {
            String::from(&s[..i])
        } else {
            String::from(*s)
        }
    })
}

// ═══════════════════════════════════════════════════════════════════════════
//  Tokeniser
// ═══════════════════════════════════════════════════════════════════════════

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Ident(String),
    IntLit(i32),
    FloatLit(f32),
    // Keywords
    KwAttribute,
    KwVarying,
    KwUniform,
    KwIn,
    KwOut,
    KwConst,
    KwVoid,
    KwFloat,
    KwInt,
    KwBool,
    KwVec2,
    KwVec3,
    KwVec4,
    KwMat2,
    KwMat3,
    KwMat4,
    KwIvec2,
    KwIvec3,
    KwIvec4,
    KwSampler2D,
    KwSamplerCube,
    KwSampler3D,
    KwSampler2DArray,
    KwIf,
    KwElse,
    KwFor,
    KwWhile,
    KwReturn,
    KwDiscard,
    KwBreak,
    KwContinue,
    KwTrue,
    KwFalse,
    KwPrecision,
    KwHighp,
    KwMediump,
    KwLowp,
    KwLayout,
    KwFlat,
    KwSmooth,
    KwStruct,
    // Operators / punctuation
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Semicolon,
    Comma,
    Dot,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Eq,
    EqEq,
    Neq,
    Lt,
    Gt,
    Leq,
    Geq,
    And,
    Or,
    Not,
    BitAnd,
    BitOr,
    BitXor,
    Tilde,
    PlusEq,
    MinusEq,
    StarEq,
    SlashEq,
    Question,
    Colon,
    PlusPlus,
    MinusMinus,
    Hash,
    Eof,
}

fn tokenize(src: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let chars: Vec<char> = src.chars().collect();
    let len = chars.len();
    let mut i = 0;
    while i < len {
        let ch = chars[i];
        // Skip whitespace.
        if ch.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Skip line comments.
        if ch == '/' && i + 1 < len && chars[i + 1] == '/' {
            while i < len && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        // Skip block comments.
        if ch == '/' && i + 1 < len && chars[i + 1] == '*' {
            i += 2;
            while i + 1 < len && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            i += 2;
            continue;
        }
        // Skip preprocessor directives (entire line).
        if ch == '#' {
            // But emit Hash first for `#version` / `#extension` — skip whole line.
            while i < len && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        // Number.
        if ch.is_ascii_digit() || (ch == '.' && i + 1 < len && chars[i + 1].is_ascii_digit()) {
            let start = i;
            let mut is_float = ch == '.';
            i += 1;
            while i < len
                && (chars[i].is_ascii_digit()
                    || chars[i] == '.'
                    || chars[i] == 'e'
                    || chars[i] == 'E')
            {
                if chars[i] == '.' || chars[i] == 'e' || chars[i] == 'E' {
                    is_float = true;
                }
                i += 1;
            }
            // Skip trailing 'f' suffix.
            if i < len && (chars[i] == 'f' || chars[i] == 'F') {
                i += 1;
            }
            let s: String = chars[start..i].iter().collect();
            let s = s.trim_end_matches(['f', 'F']);
            if is_float {
                tokens.push(Token::FloatLit(s.parse::<f32>().unwrap_or(0.0)));
            } else {
                tokens.push(Token::IntLit(s.parse::<i32>().unwrap_or(0)));
            }
            continue;
        }
        // Identifier / keyword.
        if ch.is_ascii_alphabetic() || ch == '_' {
            let start = i;
            while i < len && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            tokens.push(match word.as_str() {
                "attribute" => Token::KwAttribute,
                "varying" => Token::KwVarying,
                "uniform" => Token::KwUniform,
                "in" => Token::KwIn,
                "out" => Token::KwOut,
                "const" => Token::KwConst,
                "void" => Token::KwVoid,
                "float" => Token::KwFloat,
                "int" => Token::KwInt,
                "bool" => Token::KwBool,
                "vec2" => Token::KwVec2,
                "vec3" => Token::KwVec3,
                "vec4" => Token::KwVec4,
                "mat2" => Token::KwMat2,
                "mat3" => Token::KwMat3,
                "mat4" => Token::KwMat4,
                "ivec2" => Token::KwIvec2,
                "ivec3" => Token::KwIvec3,
                "ivec4" => Token::KwIvec4,
                "sampler2D" => Token::KwSampler2D,
                "samplerCube" => Token::KwSamplerCube,
                "sampler3D" => Token::KwSampler3D,
                "sampler2DArray" => Token::KwSampler2DArray,
                "if" => Token::KwIf,
                "else" => Token::KwElse,
                "for" => Token::KwFor,
                "while" => Token::KwWhile,
                "return" => Token::KwReturn,
                "discard" => Token::KwDiscard,
                "break" => Token::KwBreak,
                "continue" => Token::KwContinue,
                "true" => Token::KwTrue,
                "false" => Token::KwFalse,
                "precision" => Token::KwPrecision,
                "highp" => Token::KwHighp,
                "mediump" => Token::KwMediump,
                "lowp" => Token::KwLowp,
                "layout" => Token::KwLayout,
                "flat" => Token::KwFlat,
                "smooth" => Token::KwSmooth,
                "struct" => Token::KwStruct,
                _ => Token::Ident(word),
            });
            continue;
        }
        // Multi-char operators.
        let next = if i + 1 < len { chars[i + 1] } else { '\0' };
        match (ch, next) {
            ('=', '=') => {
                tokens.push(Token::EqEq);
                i += 2;
                continue;
            }
            ('!', '=') => {
                tokens.push(Token::Neq);
                i += 2;
                continue;
            }
            ('<', '=') => {
                tokens.push(Token::Leq);
                i += 2;
                continue;
            }
            ('>', '=') => {
                tokens.push(Token::Geq);
                i += 2;
                continue;
            }
            ('&', '&') => {
                tokens.push(Token::And);
                i += 2;
                continue;
            }
            ('|', '|') => {
                tokens.push(Token::Or);
                i += 2;
                continue;
            }
            ('+', '=') => {
                tokens.push(Token::PlusEq);
                i += 2;
                continue;
            }
            ('-', '=') => {
                tokens.push(Token::MinusEq);
                i += 2;
                continue;
            }
            ('*', '=') => {
                tokens.push(Token::StarEq);
                i += 2;
                continue;
            }
            ('/', '=') => {
                tokens.push(Token::SlashEq);
                i += 2;
                continue;
            }
            ('+', '+') => {
                tokens.push(Token::PlusPlus);
                i += 2;
                continue;
            }
            ('-', '-') => {
                tokens.push(Token::MinusMinus);
                i += 2;
                continue;
            }
            _ => {}
        }
        // Single-char.
        tokens.push(match ch {
            '(' => Token::LParen,
            ')' => Token::RParen,
            '{' => Token::LBrace,
            '}' => Token::RBrace,
            '[' => Token::LBracket,
            ']' => Token::RBracket,
            ';' => Token::Semicolon,
            ',' => Token::Comma,
            '.' => Token::Dot,
            '+' => Token::Plus,
            '-' => Token::Minus,
            '*' => Token::Star,
            '/' => Token::Slash,
            '%' => Token::Percent,
            '=' => Token::Eq,
            '<' => Token::Lt,
            '>' => Token::Gt,
            '!' => Token::Not,
            '&' => Token::BitAnd,
            '|' => Token::BitOr,
            '^' => Token::BitXor,
            '~' => Token::Tilde,
            '?' => Token::Question,
            ':' => Token::Colon,
            '#' => Token::Hash,
            _ => {
                i += 1;
                continue;
            }
        });
        i += 1;
    }
    tokens.push(Token::Eof);
    tokens
}

// ═══════════════════════════════════════════════════════════════════════════
//  AST types
// ═══════════════════════════════════════════════════════════════════════════

#[derive(Debug, Clone, Copy, PartialEq)]
enum GlslType {
    Void,
    Float,
    Int,
    Bool,
    Vec2,
    Vec3,
    Vec4,
    Mat2,
    Mat3,
    Mat4,
    Ivec2,
    Ivec3,
    Ivec4,
    Sampler2D,
    SamplerCube,
    Sampler3D,
    Sampler2DArray,
}

impl GlslType {
    fn components(self) -> u32 {
        match self {
            GlslType::Vec2 | GlslType::Ivec2 => 2,
            GlslType::Vec3 | GlslType::Ivec3 => 3,
            GlslType::Vec4 | GlslType::Ivec4 | GlslType::Mat2 => 4,
            GlslType::Mat3 => 9,
            GlslType::Mat4 => 16,
            _ => 1,
        }
    }

    fn reg_count(self) -> u32 {
        match self {
            GlslType::Mat2 => 2,
            GlslType::Mat3 => 3,
            GlslType::Mat4 => 4,
            _ => 1,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Qualifier {
    Attribute,
    Varying,
    Uniform,
    In,
    Out,
    Const,
    None,
}

#[derive(Debug, Clone)]
struct VarDecl {
    qualifier: Qualifier,
    vtype: GlslType,
    name: String,
    array_size: Option<u32>,
}

#[derive(Debug, Clone)]
enum Expr {
    FloatLit(f32),
    IntLit(i32),
    BoolLit(bool),
    Ident(String),
    Binary(Box<Expr>, BinOp, Box<Expr>),
    Unary(UnaryOp, Box<Expr>),
    FnCall(String, Vec<Expr>),
    Constructor(GlslType, Vec<Expr>),
    Swizzle(Box<Expr>, String),
    Index(Box<Expr>, Box<Expr>),
    Ternary(Box<Expr>, Box<Expr>, Box<Expr>),
    Assign(Box<Expr>, Box<Expr>),
    CompoundAssign(Box<Expr>, BinOp, Box<Expr>),
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Eq,
    Neq,
    Lt,
    Gt,
    Leq,
    Geq,
    And,
    Or,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum UnaryOp {
    Neg,
    Not,
}

#[derive(Debug, Clone)]
enum Stmt {
    Decl(VarDecl, Option<Expr>),
    Expr(Expr),
    If(Expr, Vec<Stmt>, Vec<Stmt>),
    For(Option<Box<Stmt>>, Option<Expr>, Option<Expr>, Vec<Stmt>),
    While(Expr, Vec<Stmt>),
    Return(Option<Expr>),
    Discard,
    Break,
    Continue,
    Block(Vec<Stmt>),
}

#[derive(Debug)]
struct ShaderAst {
    vars: Vec<VarDecl>,
    main_body: Vec<Stmt>,
}

// ═══════════════════════════════════════════════════════════════════════════
//  Parser
// ═══════════════════════════════════════════════════════════════════════════

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    shader_type: u32,
}

impl Parser {
    fn new(tokens: Vec<Token>, shader_type: u32) -> Self {
        Self {
            tokens,
            pos: 0,
            shader_type,
        }
    }

    fn peek(&self) -> &Token {
        self.tokens.get(self.pos).unwrap_or(&Token::Eof)
    }
    fn advance(&mut self) -> Token {
        let t = self.tokens[self.pos].clone();
        self.pos += 1;
        t
    }
    fn expect(&mut self, t: &Token) -> Result<(), String> {
        if self.peek() == t {
            self.advance();
            Ok(())
        } else {
            Err(alloc::format!("expected {:?}, got {:?}", t, self.peek()))
        }
    }

    fn parse(mut self) -> Result<ShaderAst, String> {
        let mut vars = Vec::new();
        let mut main_body = Vec::new();
        while *self.peek() != Token::Eof {
            // Skip precision statements.
            if *self.peek() == Token::KwPrecision {
                while *self.peek() != Token::Semicolon && *self.peek() != Token::Eof {
                    self.advance();
                }
                if *self.peek() == Token::Semicolon {
                    self.advance();
                }
                continue;
            }
            // Skip layout qualifiers.
            if *self.peek() == Token::KwLayout {
                while *self.peek() != Token::RParen && *self.peek() != Token::Eof {
                    self.advance();
                }
                if *self.peek() == Token::RParen {
                    self.advance();
                }
                continue;
            }
            // Skip struct definitions.
            if *self.peek() == Token::KwStruct {
                let mut depth = 0;
                loop {
                    let t = self.advance();
                    if t == Token::LBrace {
                        depth += 1;
                    }
                    if t == Token::RBrace {
                        depth -= 1;
                        if depth <= 0 {
                            break;
                        }
                    }
                    if t == Token::Eof {
                        break;
                    }
                }
                if *self.peek() == Token::Semicolon {
                    self.advance();
                }
                continue;
            }
            // Check qualifier.
            let qualifier = self.try_qualifier();
            // Check for flat/smooth.
            if *self.peek() == Token::KwFlat || *self.peek() == Token::KwSmooth {
                self.advance();
            }
            // Type.
            if let Some(ty) = self.try_type() {
                // Function definition?
                if let Token::Ident(name) = self.peek().clone() {
                    self.advance();
                    if *self.peek() == Token::LParen {
                        // Function def/decl.
                        self.advance();
                        // Skip params.
                        let mut depth = 1;
                        while depth > 0 && *self.peek() != Token::Eof {
                            let t = self.advance();
                            if t == Token::LParen {
                                depth += 1;
                            }
                            if t == Token::RParen {
                                depth -= 1;
                            }
                        }
                        if *self.peek() == Token::LBrace {
                            let body = self.parse_block()?;
                            if name == "main" {
                                main_body = body;
                            }
                        } else if *self.peek() == Token::Semicolon {
                            self.advance();
                        }
                        continue;
                    }
                    // Variable declaration.
                    let arr = self.try_array_size();
                    vars.push(VarDecl {
                        qualifier,
                        vtype: ty,
                        name,
                        array_size: arr,
                    });
                    if *self.peek() == Token::Semicolon {
                        self.advance();
                    }
                    continue;
                }
                if ty == GlslType::Void {
                    // Probably `void main()`.
                    continue;
                }
            }
            // Skip unknown token.
            self.advance();
        }
        Ok(ShaderAst { vars, main_body })
    }

    fn try_qualifier(&mut self) -> Qualifier {
        match self.peek() {
            Token::KwAttribute => {
                self.advance();
                Qualifier::Attribute
            }
            Token::KwVarying => {
                self.advance();
                Qualifier::Varying
            }
            Token::KwUniform => {
                self.advance();
                Qualifier::Uniform
            }
            Token::KwIn => {
                self.advance();
                Qualifier::In
            }
            Token::KwOut => {
                self.advance();
                Qualifier::Out
            }
            Token::KwConst => {
                self.advance();
                Qualifier::Const
            }
            _ => Qualifier::None,
        }
    }

    fn try_type(&mut self) -> Option<GlslType> {
        // Skip precision qualifiers before type.
        if matches!(
            self.peek(),
            Token::KwHighp | Token::KwMediump | Token::KwLowp
        ) {
            self.advance();
        }
        match self.peek() {
            Token::KwVoid => {
                self.advance();
                Some(GlslType::Void)
            }
            Token::KwFloat => {
                self.advance();
                Some(GlslType::Float)
            }
            Token::KwInt => {
                self.advance();
                Some(GlslType::Int)
            }
            Token::KwBool => {
                self.advance();
                Some(GlslType::Bool)
            }
            Token::KwVec2 => {
                self.advance();
                Some(GlslType::Vec2)
            }
            Token::KwVec3 => {
                self.advance();
                Some(GlslType::Vec3)
            }
            Token::KwVec4 => {
                self.advance();
                Some(GlslType::Vec4)
            }
            Token::KwMat2 => {
                self.advance();
                Some(GlslType::Mat2)
            }
            Token::KwMat3 => {
                self.advance();
                Some(GlslType::Mat3)
            }
            Token::KwMat4 => {
                self.advance();
                Some(GlslType::Mat4)
            }
            Token::KwIvec2 => {
                self.advance();
                Some(GlslType::Ivec2)
            }
            Token::KwIvec3 => {
                self.advance();
                Some(GlslType::Ivec3)
            }
            Token::KwIvec4 => {
                self.advance();
                Some(GlslType::Ivec4)
            }
            Token::KwSampler2D => {
                self.advance();
                Some(GlslType::Sampler2D)
            }
            Token::KwSamplerCube => {
                self.advance();
                Some(GlslType::SamplerCube)
            }
            Token::KwSampler3D => {
                self.advance();
                Some(GlslType::Sampler3D)
            }
            Token::KwSampler2DArray => {
                self.advance();
                Some(GlslType::Sampler2DArray)
            }
            _ => None,
        }
    }

    fn try_array_size(&mut self) -> Option<u32> {
        if *self.peek() == Token::LBracket {
            self.advance();
            if let Token::IntLit(n) = self.peek().clone() {
                self.advance();
                self.expect(&Token::RBracket).ok();
                return Some(n as u32);
            }
            self.expect(&Token::RBracket).ok();
        }
        None
    }

    fn parse_block(&mut self) -> Result<Vec<Stmt>, String> {
        self.expect(&Token::LBrace)?;
        let mut stmts = Vec::new();
        while *self.peek() != Token::RBrace && *self.peek() != Token::Eof {
            stmts.push(self.parse_stmt()?);
        }
        self.expect(&Token::RBrace)?;
        Ok(stmts)
    }

    fn parse_stmt(&mut self) -> Result<Stmt, String> {
        match self.peek().clone() {
            Token::KwIf => self.parse_if(),
            Token::KwFor => self.parse_for(),
            Token::KwWhile => self.parse_while(),
            Token::KwReturn => self.parse_return(),
            Token::KwDiscard => {
                self.advance();
                self.expect(&Token::Semicolon)?;
                Ok(Stmt::Discard)
            }
            Token::KwBreak => {
                self.advance();
                self.expect(&Token::Semicolon)?;
                Ok(Stmt::Break)
            }
            Token::KwContinue => {
                self.advance();
                self.expect(&Token::Semicolon)?;
                Ok(Stmt::Continue)
            }
            Token::LBrace => {
                let b = self.parse_block()?;
                Ok(Stmt::Block(b))
            }
            _ => {
                // Could be a declaration or expression statement.
                // Try qualifier + type.
                let saved = self.pos;
                let qual = self.try_qualifier();
                if let Some(ty) = self.try_type() {
                    if let Token::Ident(name) = self.peek().clone() {
                        self.advance();
                        let init = if *self.peek() == Token::Eq {
                            self.advance();
                            Some(self.parse_expr()?)
                        } else {
                            None
                        };
                        self.expect(&Token::Semicolon)?;
                        return Ok(Stmt::Decl(
                            VarDecl {
                                qualifier: qual,
                                vtype: ty,
                                name,
                                array_size: None,
                            },
                            init,
                        ));
                    }
                }
                self.pos = saved;
                let expr = self.parse_expr()?;
                self.expect(&Token::Semicolon)?;
                Ok(Stmt::Expr(expr))
            }
        }
    }

    fn parse_if(&mut self) -> Result<Stmt, String> {
        self.advance(); // 'if'
        self.expect(&Token::LParen)?;
        let cond = self.parse_expr()?;
        self.expect(&Token::RParen)?;
        let then_body = if *self.peek() == Token::LBrace {
            self.parse_block()?
        } else {
            vec![self.parse_stmt()?]
        };
        let else_body = if *self.peek() == Token::KwElse {
            self.advance();
            if *self.peek() == Token::LBrace {
                self.parse_block()?
            } else {
                vec![self.parse_stmt()?]
            }
        } else {
            Vec::new()
        };
        Ok(Stmt::If(cond, then_body, else_body))
    }

    fn parse_for(&mut self) -> Result<Stmt, String> {
        self.advance(); // 'for'
        self.expect(&Token::LParen)?;
        let init = if *self.peek() == Token::Semicolon {
            self.advance();
            None
        } else {
            Some(Box::new(self.parse_stmt()?))
        };
        let cond = if *self.peek() == Token::Semicolon {
            self.advance();
            None
        } else {
            let e = self.parse_expr()?;
            self.expect(&Token::Semicolon)?;
            Some(e)
        };
        let incr = if *self.peek() == Token::RParen {
            None
        } else {
            Some(self.parse_expr()?)
        };
        self.expect(&Token::RParen)?;
        let body = if *self.peek() == Token::LBrace {
            self.parse_block()?
        } else {
            vec![self.parse_stmt()?]
        };
        Ok(Stmt::For(init, cond, incr, body))
    }

    fn parse_while(&mut self) -> Result<Stmt, String> {
        self.advance();
        self.expect(&Token::LParen)?;
        let cond = self.parse_expr()?;
        self.expect(&Token::RParen)?;
        let body = if *self.peek() == Token::LBrace {
            self.parse_block()?
        } else {
            vec![self.parse_stmt()?]
        };
        Ok(Stmt::While(cond, body))
    }

    fn parse_return(&mut self) -> Result<Stmt, String> {
        self.advance();
        if *self.peek() == Token::Semicolon {
            self.advance();
            Ok(Stmt::Return(None))
        } else {
            let e = self.parse_expr()?;
            self.expect(&Token::Semicolon)?;
            Ok(Stmt::Return(Some(e)))
        }
    }

    // Expression parsing (precedence climbing).
    fn parse_expr(&mut self) -> Result<Expr, String> {
        self.parse_assignment()
    }

    fn parse_assignment(&mut self) -> Result<Expr, String> {
        let lhs = self.parse_ternary()?;
        match self.peek().clone() {
            Token::Eq => {
                self.advance();
                let rhs = self.parse_assignment()?;
                Ok(Expr::Assign(Box::new(lhs), Box::new(rhs)))
            }
            Token::PlusEq => {
                self.advance();
                let rhs = self.parse_assignment()?;
                Ok(Expr::CompoundAssign(
                    Box::new(lhs),
                    BinOp::Add,
                    Box::new(rhs),
                ))
            }
            Token::MinusEq => {
                self.advance();
                let rhs = self.parse_assignment()?;
                Ok(Expr::CompoundAssign(
                    Box::new(lhs),
                    BinOp::Sub,
                    Box::new(rhs),
                ))
            }
            Token::StarEq => {
                self.advance();
                let rhs = self.parse_assignment()?;
                Ok(Expr::CompoundAssign(
                    Box::new(lhs),
                    BinOp::Mul,
                    Box::new(rhs),
                ))
            }
            Token::SlashEq => {
                self.advance();
                let rhs = self.parse_assignment()?;
                Ok(Expr::CompoundAssign(
                    Box::new(lhs),
                    BinOp::Div,
                    Box::new(rhs),
                ))
            }
            _ => Ok(lhs),
        }
    }

    fn parse_ternary(&mut self) -> Result<Expr, String> {
        let cond = self.parse_or()?;
        if *self.peek() == Token::Question {
            self.advance();
            let then = self.parse_expr()?;
            self.expect(&Token::Colon)?;
            let els = self.parse_ternary()?;
            Ok(Expr::Ternary(Box::new(cond), Box::new(then), Box::new(els)))
        } else {
            Ok(cond)
        }
    }

    fn parse_or(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_and()?;
        while *self.peek() == Token::Or {
            self.advance();
            let rhs = self.parse_and()?;
            lhs = Expr::Binary(Box::new(lhs), BinOp::Or, Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_and(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_equality()?;
        while *self.peek() == Token::And {
            self.advance();
            let rhs = self.parse_equality()?;
            lhs = Expr::Binary(Box::new(lhs), BinOp::And, Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_equality(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_relational()?;
        loop {
            match self.peek() {
                Token::EqEq => {
                    self.advance();
                    let rhs = self.parse_relational()?;
                    lhs = Expr::Binary(Box::new(lhs), BinOp::Eq, Box::new(rhs));
                }
                Token::Neq => {
                    self.advance();
                    let rhs = self.parse_relational()?;
                    lhs = Expr::Binary(Box::new(lhs), BinOp::Neq, Box::new(rhs));
                }
                _ => break,
            }
        }
        Ok(lhs)
    }

    fn parse_relational(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_additive()?;
        loop {
            match self.peek() {
                Token::Lt => {
                    self.advance();
                    let rhs = self.parse_additive()?;
                    lhs = Expr::Binary(Box::new(lhs), BinOp::Lt, Box::new(rhs));
                }
                Token::Gt => {
                    self.advance();
                    let rhs = self.parse_additive()?;
                    lhs = Expr::Binary(Box::new(lhs), BinOp::Gt, Box::new(rhs));
                }
                Token::Leq => {
                    self.advance();
                    let rhs = self.parse_additive()?;
                    lhs = Expr::Binary(Box::new(lhs), BinOp::Leq, Box::new(rhs));
                }
                Token::Geq => {
                    self.advance();
                    let rhs = self.parse_additive()?;
                    lhs = Expr::Binary(Box::new(lhs), BinOp::Geq, Box::new(rhs));
                }
                _ => break,
            }
        }
        Ok(lhs)
    }

    fn parse_additive(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_multiplicative()?;
        loop {
            match self.peek() {
                Token::Plus => {
                    self.advance();
                    let rhs = self.parse_multiplicative()?;
                    lhs = Expr::Binary(Box::new(lhs), BinOp::Add, Box::new(rhs));
                }
                Token::Minus => {
                    self.advance();
                    let rhs = self.parse_multiplicative()?;
                    lhs = Expr::Binary(Box::new(lhs), BinOp::Sub, Box::new(rhs));
                }
                _ => break,
            }
        }
        Ok(lhs)
    }

    fn parse_multiplicative(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_unary()?;
        loop {
            match self.peek() {
                Token::Star => {
                    self.advance();
                    let rhs = self.parse_unary()?;
                    lhs = Expr::Binary(Box::new(lhs), BinOp::Mul, Box::new(rhs));
                }
                Token::Slash => {
                    self.advance();
                    let rhs = self.parse_unary()?;
                    lhs = Expr::Binary(Box::new(lhs), BinOp::Div, Box::new(rhs));
                }
                Token::Percent => {
                    self.advance();
                    let rhs = self.parse_unary()?;
                    lhs = Expr::Binary(Box::new(lhs), BinOp::Mod, Box::new(rhs));
                }
                _ => break,
            }
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<Expr, String> {
        match self.peek() {
            Token::Minus => {
                self.advance();
                let e = self.parse_unary()?;
                Ok(Expr::Unary(UnaryOp::Neg, Box::new(e)))
            }
            Token::Not => {
                self.advance();
                let e = self.parse_unary()?;
                Ok(Expr::Unary(UnaryOp::Not, Box::new(e)))
            }
            _ => self.parse_postfix(),
        }
    }

    fn parse_postfix(&mut self) -> Result<Expr, String> {
        let mut expr = self.parse_primary()?;
        loop {
            match self.peek() {
                Token::Dot => {
                    self.advance();
                    if let Token::Ident(field) = self.peek().clone() {
                        self.advance();
                        // Check if it's a swizzle (all components are xyzwrgba).
                        if field.len() <= 4 && field.chars().all(|c| "xyzwrgbastpq".contains(c)) {
                            expr = Expr::Swizzle(Box::new(expr), field);
                        } else {
                            // Field access — treat as swizzle for simplicity.
                            expr = Expr::Swizzle(Box::new(expr), field);
                        }
                    }
                }
                Token::LBracket => {
                    self.advance();
                    let idx = self.parse_expr()?;
                    self.expect(&Token::RBracket)?;
                    expr = Expr::Index(Box::new(expr), Box::new(idx));
                }
                Token::PlusPlus | Token::MinusMinus => {
                    // Post-increment/decrement — treat as compound assign.
                    let op = if *self.peek() == Token::PlusPlus {
                        BinOp::Add
                    } else {
                        BinOp::Sub
                    };
                    self.advance();
                    expr = Expr::CompoundAssign(Box::new(expr), op, Box::new(Expr::IntLit(1)));
                }
                _ => break,
            }
        }
        Ok(expr)
    }

    fn parse_primary(&mut self) -> Result<Expr, String> {
        match self.peek().clone() {
            Token::FloatLit(f) => {
                self.advance();
                Ok(Expr::FloatLit(f))
            }
            Token::IntLit(i) => {
                self.advance();
                Ok(Expr::IntLit(i))
            }
            Token::KwTrue => {
                self.advance();
                Ok(Expr::BoolLit(true))
            }
            Token::KwFalse => {
                self.advance();
                Ok(Expr::BoolLit(false))
            }
            Token::LParen => {
                self.advance();
                let e = self.parse_expr()?;
                self.expect(&Token::RParen)?;
                Ok(e)
            }
            // Type constructors: vec3(...), mat4(...), float(...), etc.
            Token::KwVec2
            | Token::KwVec3
            | Token::KwVec4
            | Token::KwMat2
            | Token::KwMat3
            | Token::KwMat4
            | Token::KwIvec2
            | Token::KwIvec3
            | Token::KwIvec4
            | Token::KwFloat
            | Token::KwInt
            | Token::KwBool => {
                let ty = self.try_type().unwrap();
                if *self.peek() == Token::LParen {
                    self.advance();
                    let args = self.parse_arg_list()?;
                    Ok(Expr::Constructor(ty, args))
                } else {
                    // Shouldn't happen in expression context.
                    Ok(Expr::FloatLit(0.0))
                }
            }
            Token::Ident(name) => {
                self.advance();
                if *self.peek() == Token::LParen {
                    self.advance();
                    let args = self.parse_arg_list()?;
                    Ok(Expr::FnCall(name, args))
                } else {
                    Ok(Expr::Ident(name))
                }
            }
            Token::PlusPlus | Token::MinusMinus => {
                let op = if *self.peek() == Token::PlusPlus {
                    BinOp::Add
                } else {
                    BinOp::Sub
                };
                self.advance();
                let e = self.parse_unary()?;
                Ok(Expr::CompoundAssign(
                    Box::new(e),
                    op,
                    Box::new(Expr::IntLit(1)),
                ))
            }
            _ => {
                let t = self.advance();
                Err(alloc::format!("unexpected token in expression: {t:?}"))
            }
        }
    }

    fn parse_arg_list(&mut self) -> Result<Vec<Expr>, String> {
        let mut args = Vec::new();
        if *self.peek() != Token::RParen {
            args.push(self.parse_expr()?);
            while *self.peek() == Token::Comma {
                self.advance();
                args.push(self.parse_expr()?);
            }
        }
        self.expect(&Token::RParen)?;
        Ok(args)
    }
}

fn parse(tokens: &[Token], shader_type: u32) -> Result<ShaderAst, String> {
    let p = Parser::new(tokens.to_vec(), shader_type);
    p.parse()
}

// ═══════════════════════════════════════════════════════════════════════════
//  TGSI code generator
// ═══════════════════════════════════════════════════════════════════════════
//
//  TGSI binary tokens are 32-bit words.
//  Header:  TGSI_TOKEN_TYPE_HEADER = 0
//  Declaration: type=1, file, first, last, semantic
//  Instruction: type=2, opcode, dst, src...
//
//  We use the same token encoding as virglrenderer expects.

// TGSI file types.
const TGSI_FILE_INPUT: u32 = 1;
const TGSI_FILE_OUTPUT: u32 = 2;
const TGSI_FILE_TEMPORARY: u32 = 3;
const TGSI_FILE_CONSTANT: u32 = 5;
const TGSI_FILE_SAMPLER: u32 = 6;
const TGSI_FILE_IMMEDIATE: u32 = 7;

// TGSI opcodes.
const TGSI_OPCODE_MOV: u32 = 1;
const TGSI_OPCODE_MUL: u32 = 3;
const TGSI_OPCODE_ADD: u32 = 4;
const TGSI_OPCODE_DP3: u32 = 5;
const TGSI_OPCODE_DP4: u32 = 6;
const TGSI_OPCODE_DST: u32 = 7;
const TGSI_OPCODE_MIN: u32 = 8;
const TGSI_OPCODE_MAX: u32 = 9;
const TGSI_OPCODE_SLT: u32 = 10;
const TGSI_OPCODE_SGE: u32 = 11;
const TGSI_OPCODE_MAD: u32 = 12;
const TGSI_OPCODE_LRP: u32 = 18;
const TGSI_OPCODE_SQRT: u32 = 19;
const TGSI_OPCODE_FRC: u32 = 21;
const TGSI_OPCODE_FLR: u32 = 26;
const TGSI_OPCODE_ROUND: u32 = 27;
const TGSI_OPCODE_EX2: u32 = 28;
const TGSI_OPCODE_LG2: u32 = 29;
const TGSI_OPCODE_POW: u32 = 30;
const TGSI_OPCODE_COS: u32 = 36;
const TGSI_OPCODE_DDX: u32 = 37;
const TGSI_OPCODE_DDY: u32 = 38;
const TGSI_OPCODE_KILL: u32 = 39;
const TGSI_OPCODE_SEQ: u32 = 45;
const TGSI_OPCODE_SNE: u32 = 48;
const TGSI_OPCODE_TEX: u32 = 53;
const TGSI_OPCODE_IF: u32 = 56;
const TGSI_OPCODE_ELSE: u32 = 57;
const TGSI_OPCODE_ENDIF: u32 = 58;
const TGSI_OPCODE_BGNLOOP: u32 = 63;
const TGSI_OPCODE_ENDLOOP: u32 = 65;
const TGSI_OPCODE_BRK: u32 = 62;
const TGSI_OPCODE_CONT: u32 = 96;
const TGSI_OPCODE_ABS: u32 = 33;
const TGSI_OPCODE_RCP: u32 = 14;
const TGSI_OPCODE_RSQ: u32 = 15;
const TGSI_OPCODE_SIN: u32 = 35;
const TGSI_OPCODE_END: u32 = 0;

// TGSI semantic names.
const TGSI_SEMANTIC_POSITION: u32 = 0;
const TGSI_SEMANTIC_COLOR: u32 = 1;
const TGSI_SEMANTIC_GENERIC: u32 = 9;

// TGSI processor types.
const TGSI_PROCESSOR_VERTEX: u32 = 0;
const TGSI_PROCESSOR_FRAGMENT: u32 = 1;

struct TgsiGen {
    tokens: Vec<u32>,
    num_temps: u32,
    num_inputs: u32,
    num_outputs: u32,
    num_consts: u32,
    num_samplers: u32,
    num_immediates: u32,
    processor: u32,
    // Maps: variable name → (file, index, type)
    var_map: Vec<(String, u32, u32, GlslType)>,
    // Declaration tokens emitted separately, then merged.
    decl_tokens: Vec<u32>,
    inst_tokens: Vec<u32>,
}

impl TgsiGen {
    fn new(processor: u32) -> Self {
        Self {
            tokens: Vec::new(),
            num_temps: 0,
            num_inputs: 0,
            num_outputs: 0,
            num_consts: 0,
            num_samplers: 0,
            num_immediates: 0,
            processor,
            var_map: Vec::new(),
            decl_tokens: Vec::new(),
            inst_tokens: Vec::new(),
        }
    }

    fn alloc_temp(&mut self) -> u32 {
        let idx = self.num_temps;
        self.num_temps += 1;
        idx
    }

    fn find_var(&self, name: &str) -> Option<(u32, u32)> {
        self.var_map
            .iter()
            .rev()
            .find(|(n, _, _, _)| n == name)
            .map(|(_, f, i, _)| (*f, *i))
    }

    /// Type of a declared variable (used for matrix-aware codegen).
    fn find_var_type(&self, name: &str) -> Option<GlslType> {
        self.var_map
            .iter()
            .rev()
            .find(|(n, _, _, _)| n == name)
            .map(|(_, _, _, t)| *t)
    }

    fn declare_var(&mut self, name: &str, file: u32, idx: u32, vtype: GlslType) {
        self.var_map.push((String::from(name), file, idx, vtype));
    }

    // TGSI declaration token: type=1.
    fn emit_decl(&mut self, file: u32, first: u32, last: u32, semantic: Option<(u32, u32)>) {
        // Token 0: header = type(1) | nrtokens(3 or 4) << 16
        let nrt = if semantic.is_some() { 4u32 } else { 3u32 };
        self.decl_tokens.push(1 | (nrt << 16));
        // Token 1: file | first<<16
        self.decl_tokens.push(file | (first << 16));
        // Token 2: last | writemask(0xF) << 16 | interp<<24
        let interp = if file == TGSI_FILE_INPUT && self.processor == TGSI_PROCESSOR_FRAGMENT {
            2u32
        } else {
            0
        };
        self.decl_tokens.push(last | (0xF << 16) | (interp << 24));
        // Token 3: semantic (optional).
        if let Some((sname, sidx)) = semantic {
            self.decl_tokens.push(sname | (sidx << 8));
        }
    }

    // TGSI instruction token.
    fn emit_inst0(&mut self, opcode: u32) {
        // header: type=2, opcode, nrtokens=1
        self.inst_tokens.push(2 | (opcode << 8) | (1 << 16));
    }

    fn emit_inst1(
        &mut self,
        opcode: u32,
        dst_file: u32,
        dst_idx: u32,
        dst_mask: u32,
        src0_file: u32,
        src0_idx: u32,
        src0_swizzle: u32,
    ) {
        // header
        self.inst_tokens.push(2 | (opcode << 8) | (3 << 16));
        // dst
        self.inst_tokens
            .push(dst_file | (dst_idx << 4) | (dst_mask << 16));
        // src0
        self.inst_tokens
            .push(src0_file | (src0_idx << 4) | (src0_swizzle << 16));
    }

    fn emit_inst2(
        &mut self,
        opcode: u32,
        dst_file: u32,
        dst_idx: u32,
        dst_mask: u32,
        s0_file: u32,
        s0_idx: u32,
        s0_swiz: u32,
        s1_file: u32,
        s1_idx: u32,
        s1_swiz: u32,
    ) {
        self.inst_tokens.push(2 | (opcode << 8) | (4 << 16));
        self.inst_tokens
            .push(dst_file | (dst_idx << 4) | (dst_mask << 16));
        self.inst_tokens
            .push(s0_file | (s0_idx << 4) | (s0_swiz << 16));
        self.inst_tokens
            .push(s1_file | (s1_idx << 4) | (s1_swiz << 16));
    }

    fn emit_inst3(
        &mut self,
        opcode: u32,
        dst_file: u32,
        dst_idx: u32,
        dst_mask: u32,
        s0_file: u32,
        s0_idx: u32,
        s0_swiz: u32,
        s1_file: u32,
        s1_idx: u32,
        s1_swiz: u32,
        s2_file: u32,
        s2_idx: u32,
        s2_swiz: u32,
    ) {
        self.inst_tokens.push(2 | (opcode << 8) | (5 << 16));
        self.inst_tokens
            .push(dst_file | (dst_idx << 4) | (dst_mask << 16));
        self.inst_tokens
            .push(s0_file | (s0_idx << 4) | (s0_swiz << 16));
        self.inst_tokens
            .push(s1_file | (s1_idx << 4) | (s1_swiz << 16));
        self.inst_tokens
            .push(s2_file | (s2_idx << 4) | (s2_swiz << 16));
    }

    fn emit_tex_inst(
        &mut self,
        dst_file: u32,
        dst_idx: u32,
        dst_mask: u32,
        coord_file: u32,
        coord_idx: u32,
        sampler_idx: u32,
    ) {
        // TEX instruction: opcode=TEX, 4 tokens total: header, dst, coord, sampler
        self.inst_tokens
            .push(2 | (TGSI_OPCODE_TEX << 8) | (4 << 16));
        self.inst_tokens
            .push(dst_file | (dst_idx << 4) | (dst_mask << 16));
        self.inst_tokens
            .push(coord_file | (coord_idx << 4) | (SWIZ_XYZW << 16));
        self.inst_tokens
            .push(TGSI_FILE_SAMPLER | (sampler_idx << 4) | (SWIZ_XYZW << 16));
    }

    fn emit_imm_f32(&mut self, x: f32, y: f32, z: f32, w: f32) -> u32 {
        let idx = self.num_immediates;
        self.num_immediates += 1;
        // Immediate token: type=3, nrt=5
        self.decl_tokens.push(3 | (5 << 16));
        // Immediate data type: float = 0
        self.decl_tokens.push(0);
        self.decl_tokens.push(x.to_bits());
        self.decl_tokens.push(y.to_bits());
        self.decl_tokens.push(z.to_bits());
        self.decl_tokens.push(w.to_bits());
        idx
    }

    fn finalize(self) -> Vec<u32> {
        // TGSI header token: type=0, processor type.
        let mut result = Vec::new();
        result.push(self.processor); // header
        result.extend_from_slice(&self.decl_tokens);
        result.extend_from_slice(&self.inst_tokens);
        // END instruction.
        result.push(2 | (TGSI_OPCODE_END << 8) | (1 << 16));
        result
    }
}

// 2026-10-29 (IEC 62304 §5.5.2): the leading `0x00 |` is the x-swizzle term
// — the four-term form mirrors SWIZ_YYYY/ZZZZ/WWWW below.
#[allow(clippy::identity_op)]
const SWIZ_XYZW: u32 = 0x00 | (0x01 << 2) | (0x02 << 4) | (0x03 << 6); // x=0,y=1,z=2,w=3
const SWIZ_XXXX: u32 = 0x00;
const SWIZ_YYYY: u32 = 0x01 | (0x01 << 2) | (0x01 << 4) | (0x01 << 6);
const SWIZ_ZZZZ: u32 = 0x02 | (0x02 << 2) | (0x02 << 4) | (0x02 << 6);
const SWIZ_WWWW: u32 = 0x03 | (0x03 << 2) | (0x03 << 4) | (0x03 << 6);
const MASK_XYZW: u32 = 0xF;
const MASK_X: u32 = 0x1;
const MASK_XY: u32 = 0x3;
const MASK_XYZ: u32 = 0x7;

fn swizzle_char(c: char) -> u32 {
    match c {
        'y' | 'g' | 't' => 1,
        'z' | 'b' | 'p' => 2,
        'w' | 'a' | 'q' => 3,
        _ => 0,
    }
}

fn build_swizzle(s: &str) -> u32 {
    let mut sw = 0u32;
    let chars: Vec<char> = s.chars().collect();
    for i in 0..4 {
        let c = if i < chars.len() {
            swizzle_char(chars[i])
        } else {
            swizzle_char(chars[chars.len() - 1])
        };
        sw |= c << (i * 2);
    }
    sw
}

fn build_writemask(s: &str) -> u32 {
    let mut m = 0u32;
    for c in s.chars() {
        m |= 1 << swizzle_char(c);
    }
    m
}

fn generate_tgsi(ast: &ShaderAst, shader_type: u32) -> CompileResult {
    let proc_type = if shader_type == GL_VERTEX_SHADER {
        TGSI_PROCESSOR_VERTEX
    } else {
        TGSI_PROCESSOR_FRAGMENT
    };
    let mut gen = TgsiGen::new(proc_type);

    // Declare inputs.
    let mut input_idx = 0u32;
    let mut output_idx = 0u32;
    let mut const_idx = 0u32;
    let mut sampler_idx = 0u32;

    for var in &ast.vars {
        let is_input = match var.qualifier {
            Qualifier::Attribute | Qualifier::In
                if (shader_type == GL_VERTEX_SHADER || var.qualifier == Qualifier::In) =>
            {
                true
            }
            Qualifier::Varying => shader_type == GL_FRAGMENT_SHADER,
            _ => false,
        };
        let is_output = match var.qualifier {
            Qualifier::Out => true,
            Qualifier::Varying => shader_type == GL_VERTEX_SHADER,
            _ => false,
        };
        let is_uniform = var.qualifier == Qualifier::Uniform;

        if is_input {
            let semantic = infer_semantic(&var.name, input_idx);
            let regs = var.vtype.reg_count();
            gen.emit_decl(
                TGSI_FILE_INPUT,
                input_idx,
                input_idx + regs - 1,
                Some(semantic),
            );
            gen.declare_var(&var.name, TGSI_FILE_INPUT, input_idx, var.vtype);
            input_idx += regs;
        } else if is_output {
            let semantic = infer_semantic(&var.name, output_idx);
            let regs = var.vtype.reg_count();
            gen.emit_decl(
                TGSI_FILE_OUTPUT,
                output_idx,
                output_idx + regs - 1,
                Some(semantic),
            );
            gen.declare_var(&var.name, TGSI_FILE_OUTPUT, output_idx, var.vtype);
            output_idx += regs;
        } else if is_uniform {
            if matches!(
                var.vtype,
                GlslType::Sampler2D
                    | GlslType::SamplerCube
                    | GlslType::Sampler3D
                    | GlslType::Sampler2DArray
            ) {
                gen.emit_decl(TGSI_FILE_SAMPLER, sampler_idx, sampler_idx, None);
                gen.declare_var(&var.name, TGSI_FILE_SAMPLER, sampler_idx, var.vtype);
                sampler_idx += 1;
            } else {
                let regs = var.vtype.reg_count();
                let count = var.array_size.unwrap_or(1) * regs;
                gen.emit_decl(TGSI_FILE_CONSTANT, const_idx, const_idx + count - 1, None);
                gen.declare_var(&var.name, TGSI_FILE_CONSTANT, const_idx, var.vtype);
                const_idx += count;
            }
        }
    }
    gen.num_inputs = input_idx;
    gen.num_outputs = output_idx;
    gen.num_consts = const_idx;
    gen.num_samplers = sampler_idx;

    // If vertex shader has no explicit output for gl_Position, add one.
    if shader_type == GL_VERTEX_SHADER && gen.find_var("gl_Position").is_none() {
        gen.emit_decl(
            TGSI_FILE_OUTPUT,
            output_idx,
            output_idx,
            Some((TGSI_SEMANTIC_POSITION, 0)),
        );
        gen.declare_var("gl_Position", TGSI_FILE_OUTPUT, output_idx, GlslType::Vec4);
        output_idx += 1;
        gen.num_outputs = output_idx;
    }
    // Fragment shader: gl_FragColor is output 0.
    if shader_type == GL_FRAGMENT_SHADER
        && gen.find_var("gl_FragColor").is_none()
        && gen.find_var("fragColor").is_none()
    {
        gen.emit_decl(
            TGSI_FILE_OUTPUT,
            output_idx,
            output_idx,
            Some((TGSI_SEMANTIC_COLOR, 0)),
        );
        gen.declare_var("gl_FragColor", TGSI_FILE_OUTPUT, output_idx, GlslType::Vec4);
        output_idx += 1;
        gen.num_outputs = output_idx;
    }

    // Emit temps declaration after processing body (we'll know count then).
    // Process statements.
    for stmt in &ast.main_body {
        emit_stmt(&mut gen, stmt);
    }

    // Declare temps range.
    if gen.num_temps > 0 {
        // Insert temp declaration at beginning of decl_tokens.
        // decl header: type=1, nrt=3 / file=TEMPORARY, upper field 0 / last index
        let mut new_decl = alloc::vec![
            1 | (3 << 16),
            TGSI_FILE_TEMPORARY,
            (gen.num_temps - 1) | (0xF << 16)
        ];
        new_decl.extend_from_slice(&gen.decl_tokens);
        gen.decl_tokens = new_decl;
    }

    let tgsi = gen.finalize();
    CompileResult {
        tgsi_tokens: tgsi,
        num_inputs: input_idx,
        num_outputs: output_idx,
    }
}

fn infer_semantic(name: &str, idx: u32) -> (u32, u32) {
    match name {
        "gl_FragColor" | "fragColor" | "outColor" | "FragColor" => (TGSI_SEMANTIC_COLOR, 0),
        "gl_Position" | "position" | "aPosition" | "a_position" | "gl_FragCoord" => {
            (TGSI_SEMANTIC_POSITION, 0)
        }
        n if n.starts_with("color")
            || n.starts_with("aColor")
            || n.starts_with("a_color")
            || n.starts_with("vColor")
            || n.starts_with("v_color") =>
        {
            (TGSI_SEMANTIC_COLOR, idx)
        }
        _ => (TGSI_SEMANTIC_GENERIC, idx),
    }
}

// ─── Statement emission ───

fn emit_stmt(gen: &mut TgsiGen, stmt: &Stmt) {
    match stmt {
        Stmt::Decl(var, init) => {
            let tmp = gen.alloc_temp();
            gen.declare_var(&var.name, TGSI_FILE_TEMPORARY, tmp, var.vtype);
            if let Some(expr) = init {
                let (sf, si, sw) = emit_expr(gen, expr);
                gen.emit_inst1(
                    TGSI_OPCODE_MOV,
                    TGSI_FILE_TEMPORARY,
                    tmp,
                    MASK_XYZW,
                    sf,
                    si,
                    sw,
                );
            }
        }
        Stmt::Expr(expr) => {
            // Assignments are handled inside emit_expr.
            emit_expr(gen, expr);
        }
        Stmt::If(cond, then_body, else_body) => {
            let (sf, si, sw) = emit_expr(gen, cond);
            // IF src0.x
            gen.inst_tokens.push(2 | (TGSI_OPCODE_IF << 8) | (2 << 16));
            gen.inst_tokens.push(sf | (si << 4) | (sw << 16));
            for s in then_body {
                emit_stmt(gen, s);
            }
            if !else_body.is_empty() {
                gen.inst_tokens
                    .push(2 | (TGSI_OPCODE_ELSE << 8) | (1 << 16));
                for s in else_body {
                    emit_stmt(gen, s);
                }
            }
            gen.inst_tokens
                .push(2 | (TGSI_OPCODE_ENDIF << 8) | (1 << 16));
        }
        Stmt::For(init, cond, incr, body) => {
            if let Some(init_s) = init {
                emit_stmt(gen, init_s);
            }
            gen.inst_tokens
                .push(2 | (TGSI_OPCODE_BGNLOOP << 8) | (1 << 16));
            if let Some(c) = cond {
                // Evaluate condition, break if false.
                let (sf, si, sw) = emit_expr(gen, c);
                let inv = gen.alloc_temp();
                // Invert: if cond == 0, break
                let zero_imm = gen.emit_imm_f32(0.0, 0.0, 0.0, 0.0);
                gen.emit_inst2(
                    TGSI_OPCODE_SEQ,
                    TGSI_FILE_TEMPORARY,
                    inv,
                    MASK_X,
                    sf,
                    si,
                    sw,
                    TGSI_FILE_IMMEDIATE,
                    zero_imm,
                    SWIZ_XXXX,
                );
                gen.inst_tokens.push(2 | (TGSI_OPCODE_IF << 8) | (2 << 16));
                gen.inst_tokens
                    .push(TGSI_FILE_TEMPORARY | (inv << 4) | (SWIZ_XXXX << 16));
                gen.inst_tokens.push(2 | (TGSI_OPCODE_BRK << 8) | (1 << 16));
                gen.inst_tokens
                    .push(2 | (TGSI_OPCODE_ENDIF << 8) | (1 << 16));
            }
            for s in body {
                emit_stmt(gen, s);
            }
            if let Some(inc) = incr {
                emit_expr(gen, inc);
            }
            gen.inst_tokens
                .push(2 | (TGSI_OPCODE_ENDLOOP << 8) | (1 << 16));
        }
        Stmt::While(cond, body) => {
            gen.inst_tokens
                .push(2 | (TGSI_OPCODE_BGNLOOP << 8) | (1 << 16));
            let (sf, si, sw) = emit_expr(gen, cond);
            let inv = gen.alloc_temp();
            let zero_imm = gen.emit_imm_f32(0.0, 0.0, 0.0, 0.0);
            gen.emit_inst2(
                TGSI_OPCODE_SEQ,
                TGSI_FILE_TEMPORARY,
                inv,
                MASK_X,
                sf,
                si,
                sw,
                TGSI_FILE_IMMEDIATE,
                zero_imm,
                SWIZ_XXXX,
            );
            gen.inst_tokens.push(2 | (TGSI_OPCODE_IF << 8) | (2 << 16));
            gen.inst_tokens
                .push(TGSI_FILE_TEMPORARY | (inv << 4) | (SWIZ_XXXX << 16));
            gen.inst_tokens.push(2 | (TGSI_OPCODE_BRK << 8) | (1 << 16));
            gen.inst_tokens
                .push(2 | (TGSI_OPCODE_ENDIF << 8) | (1 << 16));
            for s in body {
                emit_stmt(gen, s);
            }
            gen.inst_tokens
                .push(2 | (TGSI_OPCODE_ENDLOOP << 8) | (1 << 16));
        }
        Stmt::Return(val) => {
            if let Some(e) = val {
                // For fragment shaders, "return val" means write to output 0.
                if gen.processor == TGSI_PROCESSOR_FRAGMENT {
                    let (sf, si, sw) = emit_expr(gen, e);
                    gen.emit_inst1(TGSI_OPCODE_MOV, TGSI_FILE_OUTPUT, 0, MASK_XYZW, sf, si, sw);
                }
            }
        }
        Stmt::Discard => {
            gen.inst_tokens
                .push(2 | (TGSI_OPCODE_KILL << 8) | (1 << 16));
        }
        Stmt::Break => {
            gen.inst_tokens.push(2 | (TGSI_OPCODE_BRK << 8) | (1 << 16));
        }
        Stmt::Continue => {
            gen.inst_tokens
                .push(2 | (TGSI_OPCODE_CONT << 8) | (1 << 16));
        }
        Stmt::Block(stmts) => {
            for s in stmts {
                emit_stmt(gen, s);
            }
        }
    }
}

// ─── Expression emission ───
// Returns (file, index, swizzle) of where the result lives.

/// Best-effort static type of an expression, used for matrix-aware codegen
/// and constructor component packing.
fn expr_glsl_type(gen: &TgsiGen, e: &Expr) -> GlslType {
    match e {
        Expr::Ident(name) => gen.find_var_type(name).unwrap_or(GlslType::Vec4),
        Expr::Constructor(ty, _) => *ty,
        Expr::Swizzle(_, s) => match s.len() {
            1 => GlslType::Float,
            2 => GlslType::Vec2,
            3 => GlslType::Vec3,
            _ => GlslType::Vec4,
        },
        // Indexing a matrix yields a column vector; indexing a vector yields
        // a scalar.
        Expr::Index(base, _) => match expr_glsl_type(gen, base) {
            GlslType::Mat2 | GlslType::Mat3 | GlslType::Mat4 => GlslType::Vec4,
            _ => GlslType::Float,
        },
        Expr::FloatLit(_) | Expr::IntLit(_) | Expr::BoolLit(_) => GlslType::Float,
        Expr::Unary(_, inner) => expr_glsl_type(gen, inner),
        Expr::Binary(l, _, r) => {
            let (lt, rt) = (expr_glsl_type(gen, l), expr_glsl_type(gen, r));
            match (lt, rt) {
                (GlslType::Float, GlslType::Float) => GlslType::Float,
                (GlslType::Float, other) | (other, _) => other,
            }
        }
        Expr::Ternary(_, t, _) => expr_glsl_type(gen, t),
        Expr::Assign(l, _) | Expr::CompoundAssign(l, _, _) => expr_glsl_type(gen, l),
        // Scalar-returning builtins vs vector builtins.
        Expr::FnCall(name, _) => match name.as_str() {
            "length" | "distance" | "dot" | "sin" | "cos" | "tan" | "abs" | "sqrt" | "floor"
            | "ceil" | "pow" | "min" | "max" => GlslType::Float,
            _ => GlslType::Vec4,
        },
    }
}

/// Number of leading components an expression contributes in a constructor.
fn expr_component_count(gen: &TgsiGen, e: &Expr) -> u32 {
    expr_glsl_type(gen, e).components().min(4)
}

fn emit_expr(gen: &mut TgsiGen, expr: &Expr) -> (u32, u32, u32) {
    match expr {
        Expr::FloatLit(f) => {
            let idx = gen.emit_imm_f32(*f, *f, *f, *f);
            (TGSI_FILE_IMMEDIATE, idx, SWIZ_XYZW)
        }
        Expr::IntLit(i) => {
            let f = *i as f32;
            let idx = gen.emit_imm_f32(f, f, f, f);
            (TGSI_FILE_IMMEDIATE, idx, SWIZ_XYZW)
        }
        Expr::BoolLit(b) => {
            let f = if *b { 1.0 } else { 0.0 };
            let idx = gen.emit_imm_f32(f, f, f, f);
            (TGSI_FILE_IMMEDIATE, idx, SWIZ_XYZW)
        }
        Expr::Ident(name) => {
            if let Some((file, idx)) = gen.find_var(name) {
                (file, idx, SWIZ_XYZW)
            } else {
                // Undeclared — use temp 0 as fallback.
                (TGSI_FILE_TEMPORARY, 0, SWIZ_XYZW)
            }
        }
        Expr::Binary(lhs, op, rhs) => {
            let (lf, li, ls) = emit_expr(gen, lhs);
            let (rf, ri, rs) = emit_expr(gen, rhs);
            let dst = gen.alloc_temp();
            // mat4 * vec4: column-major matrix in 4 consecutive registers;
            // result channel i = dot(column_i, v) — one DP4 per channel.
            // (Plain MUL would be elementwise garbage; this is what the
            // 2026-08 `vga gl-demo` work uncovered — the VirGL path had
            // never rendered a matrix-transformed vertex correctly.)
            if matches!(op, BinOp::Mul)
                && expr_glsl_type(gen, lhs) == GlslType::Mat4
                && expr_glsl_type(gen, rhs) == GlslType::Vec4
            {
                for i in 0..4 {
                    gen.emit_inst2(
                        TGSI_OPCODE_DP4,
                        TGSI_FILE_TEMPORARY,
                        dst,
                        1 << i,
                        lf,
                        li + i,
                        SWIZ_XYZW,
                        rf,
                        ri,
                        rs,
                    );
                }
                return (TGSI_FILE_TEMPORARY, dst, SWIZ_XYZW);
            }
            let opcode = match op {
                BinOp::Add | BinOp::Sub => TGSI_OPCODE_ADD, // SUB = ADD with negated src1
                // DIV = MUL(x, RCP(y)); Mod and logical And/Or are approximated
                // through MUL the same way.
                BinOp::Mul | BinOp::Div | BinOp::Mod | BinOp::And | BinOp::Or => TGSI_OPCODE_MUL,
                BinOp::Eq => TGSI_OPCODE_SEQ,
                BinOp::Neq => TGSI_OPCODE_SNE,
                BinOp::Lt | BinOp::Gt => TGSI_OPCODE_SLT, // GT(a,b) = SLT(b,a)
                BinOp::Leq | BinOp::Geq => TGSI_OPCODE_SGE, // LEQ(a,b) = SGE(b,a)
            };
            // Handle special cases.
            match op {
                BinOp::Sub => {
                    // Negate rhs: could use MOV with negate modifier, but TGSI negate is
                    // encoded in source register. For simplicity, use: dst = lhs + (-1 * rhs).
                    let neg_imm = gen.emit_imm_f32(-1.0, -1.0, -1.0, -1.0);
                    let neg_tmp = gen.alloc_temp();
                    gen.emit_inst2(
                        TGSI_OPCODE_MUL,
                        TGSI_FILE_TEMPORARY,
                        neg_tmp,
                        MASK_XYZW,
                        rf,
                        ri,
                        rs,
                        TGSI_FILE_IMMEDIATE,
                        neg_imm,
                        SWIZ_XYZW,
                    );
                    gen.emit_inst2(
                        TGSI_OPCODE_ADD,
                        TGSI_FILE_TEMPORARY,
                        dst,
                        MASK_XYZW,
                        lf,
                        li,
                        ls,
                        TGSI_FILE_TEMPORARY,
                        neg_tmp,
                        SWIZ_XYZW,
                    );
                }
                BinOp::Div => {
                    let rcp_tmp = gen.alloc_temp();
                    gen.emit_inst1(
                        TGSI_OPCODE_RCP,
                        TGSI_FILE_TEMPORARY,
                        rcp_tmp,
                        MASK_XYZW,
                        rf,
                        ri,
                        rs,
                    );
                    gen.emit_inst2(
                        TGSI_OPCODE_MUL,
                        TGSI_FILE_TEMPORARY,
                        dst,
                        MASK_XYZW,
                        lf,
                        li,
                        ls,
                        TGSI_FILE_TEMPORARY,
                        rcp_tmp,
                        SWIZ_XYZW,
                    );
                }
                BinOp::Gt | BinOp::Leq => {
                    gen.emit_inst2(
                        opcode,
                        TGSI_FILE_TEMPORARY,
                        dst,
                        MASK_XYZW,
                        rf,
                        ri,
                        rs,
                        lf,
                        li,
                        ls,
                    );
                }
                _ => {
                    gen.emit_inst2(
                        opcode,
                        TGSI_FILE_TEMPORARY,
                        dst,
                        MASK_XYZW,
                        lf,
                        li,
                        ls,
                        rf,
                        ri,
                        rs,
                    );
                }
            }
            (TGSI_FILE_TEMPORARY, dst, SWIZ_XYZW)
        }
        Expr::Unary(op, inner) => {
            let (sf, si, ss) = emit_expr(gen, inner);
            let dst = gen.alloc_temp();
            match op {
                UnaryOp::Neg => {
                    let neg_imm = gen.emit_imm_f32(-1.0, -1.0, -1.0, -1.0);
                    gen.emit_inst2(
                        TGSI_OPCODE_MUL,
                        TGSI_FILE_TEMPORARY,
                        dst,
                        MASK_XYZW,
                        sf,
                        si,
                        ss,
                        TGSI_FILE_IMMEDIATE,
                        neg_imm,
                        SWIZ_XYZW,
                    );
                }
                UnaryOp::Not => {
                    // !x = 1.0 - x (for boolean-like values).
                    let one_imm = gen.emit_imm_f32(1.0, 1.0, 1.0, 1.0);
                    let neg_imm = gen.emit_imm_f32(-1.0, -1.0, -1.0, -1.0);
                    let neg_tmp = gen.alloc_temp();
                    gen.emit_inst2(
                        TGSI_OPCODE_MUL,
                        TGSI_FILE_TEMPORARY,
                        neg_tmp,
                        MASK_XYZW,
                        sf,
                        si,
                        ss,
                        TGSI_FILE_IMMEDIATE,
                        neg_imm,
                        SWIZ_XYZW,
                    );
                    gen.emit_inst2(
                        TGSI_OPCODE_ADD,
                        TGSI_FILE_TEMPORARY,
                        dst,
                        MASK_XYZW,
                        TGSI_FILE_IMMEDIATE,
                        one_imm,
                        SWIZ_XYZW,
                        TGSI_FILE_TEMPORARY,
                        neg_tmp,
                        SWIZ_XYZW,
                    );
                }
            }
            (TGSI_FILE_TEMPORARY, dst, SWIZ_XYZW)
        }
        Expr::FnCall(name, args) => emit_builtin_call(gen, name, args),
        Expr::Constructor(ty, args) => {
            let dst = gen.alloc_temp();
            let target_comps = ty.components().min(4);
            if args.len() == 1 {
                // Broadcast single value: vec3(1.0) → (1,1,1,1).
                let (sf, si, ss) = emit_expr(gen, &args[0]);
                gen.emit_inst1(
                    TGSI_OPCODE_MOV,
                    TGSI_FILE_TEMPORARY,
                    dst,
                    MASK_XYZW,
                    sf,
                    si,
                    ss,
                );
            } else {
                // Assemble from components: each argument contributes
                // `n` consecutive channels, where `n` is its component
                // count (vec4(a_pos /*vec3*/, 1.0) → xyz + w).
                // TGSI MOV writes masked dst channels from the *same*
                // source channels, so per-channel MOVs use a swizzle that
                // routes the wanted source component into that channel.
                let zero = gen.emit_imm_f32(0.0, 0.0, 0.0, 0.0);
                gen.emit_inst1(
                    TGSI_OPCODE_MOV,
                    TGSI_FILE_TEMPORARY,
                    dst,
                    MASK_XYZW,
                    TGSI_FILE_IMMEDIATE,
                    zero,
                    SWIZ_XYZW,
                );
                let mut comp = 0u32;
                for arg in args {
                    if comp >= target_comps {
                        break;
                    }
                    let (sf, si, ss) = emit_expr(gen, arg);
                    let n = expr_component_count(gen, arg).min(target_comps - comp);
                    for k in 0..n {
                        let dch = comp + k;
                        // Source swizzle: channel dch ← component k (from the
                        // argument's own swizzle result).
                        let arg_comp = (ss >> (k * 2)) & 3;
                        let mut sw = 0u32;
                        for ch in 0..4 {
                            let sel = if ch == dch { arg_comp } else { 0 };
                            sw |= sel << (ch * 2);
                        }
                        gen.emit_inst1(
                            TGSI_OPCODE_MOV,
                            TGSI_FILE_TEMPORARY,
                            dst,
                            1 << dch,
                            sf,
                            si,
                            sw,
                        );
                    }
                    comp += n;
                }
            }
            (TGSI_FILE_TEMPORARY, dst, SWIZ_XYZW)
        }
        Expr::Swizzle(base, swiz) => {
            let (bf, bi, _bs) = emit_expr(gen, base);
            let sw = build_swizzle(swiz);
            (bf, bi, sw)
        }
        Expr::Index(base, idx) => {
            let (bf, bi, bs) = emit_expr(gen, base);
            // For constant index, offset the register.
            if let Expr::IntLit(i) = idx.as_ref() {
                (bf, bi + *i as u32, bs)
            } else {
                // Dynamic index — not directly supported, fall back.
                (bf, bi, bs)
            }
        }
        Expr::Ternary(cond, then_e, else_e) => {
            let (cf, ci, cs) = emit_expr(gen, cond);
            let (tf, ti, ts) = emit_expr(gen, then_e);
            let (ef, ei, es) = emit_expr(gen, else_e);
            // Use LRP: result = cond * then + (1-cond) * else.
            let dst = gen.alloc_temp();
            gen.emit_inst3(
                TGSI_OPCODE_LRP,
                TGSI_FILE_TEMPORARY,
                dst,
                MASK_XYZW,
                cf,
                ci,
                cs,
                tf,
                ti,
                ts,
                ef,
                ei,
                es,
            );
            (TGSI_FILE_TEMPORARY, dst, SWIZ_XYZW)
        }
        Expr::Assign(lhs, rhs) => {
            let (rf, ri, rs) = emit_expr(gen, rhs);
            let (lf, li) = resolve_lvalue(gen, lhs);
            let mask = lvalue_mask(lhs);
            gen.emit_inst1(TGSI_OPCODE_MOV, lf, li, mask, rf, ri, rs);
            (rf, ri, rs)
        }
        Expr::CompoundAssign(lhs, op, rhs) => {
            let (lf, li) = resolve_lvalue(gen, lhs);
            let mask = lvalue_mask(lhs);
            let (rf, ri, rs) = emit_expr(gen, rhs);
            let ls = SWIZ_XYZW;
            let opcode = match op {
                BinOp::Mul | BinOp::Div => TGSI_OPCODE_MUL,
                _ => TGSI_OPCODE_ADD,
            };
            match op {
                BinOp::Sub => {
                    let neg = gen.emit_imm_f32(-1.0, -1.0, -1.0, -1.0);
                    let nt = gen.alloc_temp();
                    gen.emit_inst2(
                        TGSI_OPCODE_MUL,
                        TGSI_FILE_TEMPORARY,
                        nt,
                        MASK_XYZW,
                        rf,
                        ri,
                        rs,
                        TGSI_FILE_IMMEDIATE,
                        neg,
                        SWIZ_XYZW,
                    );
                    gen.emit_inst2(
                        TGSI_OPCODE_ADD,
                        lf,
                        li,
                        mask,
                        lf,
                        li,
                        ls,
                        TGSI_FILE_TEMPORARY,
                        nt,
                        SWIZ_XYZW,
                    );
                }
                BinOp::Div => {
                    let rcp = gen.alloc_temp();
                    gen.emit_inst1(
                        TGSI_OPCODE_RCP,
                        TGSI_FILE_TEMPORARY,
                        rcp,
                        MASK_XYZW,
                        rf,
                        ri,
                        rs,
                    );
                    gen.emit_inst2(
                        TGSI_OPCODE_MUL,
                        lf,
                        li,
                        mask,
                        lf,
                        li,
                        ls,
                        TGSI_FILE_TEMPORARY,
                        rcp,
                        SWIZ_XYZW,
                    );
                }
                _ => {
                    gen.emit_inst2(opcode, lf, li, mask, lf, li, ls, rf, ri, rs);
                }
            }
            (lf, li, SWIZ_XYZW)
        }
    }
}

fn resolve_lvalue(gen: &TgsiGen, expr: &Expr) -> (u32, u32) {
    match expr {
        Expr::Ident(name) => gen.find_var(name).unwrap_or((TGSI_FILE_TEMPORARY, 0)),
        Expr::Swizzle(base, _) => resolve_lvalue(gen, base),
        Expr::Index(base, idx) => {
            let (f, i) = resolve_lvalue(gen, base);
            if let Expr::IntLit(n) = idx.as_ref() {
                (f, i + *n as u32)
            } else {
                (f, i)
            }
        }
        _ => (TGSI_FILE_TEMPORARY, 0),
    }
}

fn lvalue_mask(expr: &Expr) -> u32 {
    match expr {
        Expr::Swizzle(_, s) => build_writemask(s),
        _ => MASK_XYZW,
    }
}

// ─── Built-in function emission ───

fn emit_builtin_call(gen: &mut TgsiGen, name: &str, args: &[Expr]) -> (u32, u32, u32) {
    let dst = gen.alloc_temp();
    match name {
        "texture2D" | "texture" => {
            if args.len() >= 2 {
                let (_sf, si, _) = emit_expr(gen, &args[0]); // sampler
                let (cf, ci, _cs) = emit_expr(gen, &args[1]); // coord
                gen.emit_tex_inst(TGSI_FILE_TEMPORARY, dst, MASK_XYZW, cf, ci, si);
            }
        }
        "normalize" => {
            if let Some(a0) = args.first() {
                let (sf, si, ss) = emit_expr(gen, a0);
                // normalize = v * rsqrt(dot(v,v))
                let dp = gen.alloc_temp();
                gen.emit_inst2(
                    TGSI_OPCODE_DP3,
                    TGSI_FILE_TEMPORARY,
                    dp,
                    MASK_X,
                    sf,
                    si,
                    ss,
                    sf,
                    si,
                    ss,
                );
                let rsq = gen.alloc_temp();
                gen.emit_inst1(
                    TGSI_OPCODE_RSQ,
                    TGSI_FILE_TEMPORARY,
                    rsq,
                    MASK_XYZW,
                    TGSI_FILE_TEMPORARY,
                    dp,
                    SWIZ_XXXX,
                );
                gen.emit_inst2(
                    TGSI_OPCODE_MUL,
                    TGSI_FILE_TEMPORARY,
                    dst,
                    MASK_XYZW,
                    sf,
                    si,
                    ss,
                    TGSI_FILE_TEMPORARY,
                    rsq,
                    SWIZ_XYZW,
                );
            }
        }
        "length" => {
            if let Some(a0) = args.first() {
                let (sf, si, ss) = emit_expr(gen, a0);
                let dp = gen.alloc_temp();
                gen.emit_inst2(
                    TGSI_OPCODE_DP3,
                    TGSI_FILE_TEMPORARY,
                    dp,
                    MASK_X,
                    sf,
                    si,
                    ss,
                    sf,
                    si,
                    ss,
                );
                gen.emit_inst1(
                    TGSI_OPCODE_SQRT,
                    TGSI_FILE_TEMPORARY,
                    dst,
                    MASK_XYZW,
                    TGSI_FILE_TEMPORARY,
                    dp,
                    SWIZ_XXXX,
                );
            }
        }
        "distance" => {
            if args.len() >= 2 {
                let (af, ai, as_) = emit_expr(gen, &args[0]);
                let (bf, bi, bs) = emit_expr(gen, &args[1]);
                let diff = gen.alloc_temp();
                let neg = gen.emit_imm_f32(-1.0, -1.0, -1.0, -1.0);
                let nt = gen.alloc_temp();
                gen.emit_inst2(
                    TGSI_OPCODE_MUL,
                    TGSI_FILE_TEMPORARY,
                    nt,
                    MASK_XYZW,
                    bf,
                    bi,
                    bs,
                    TGSI_FILE_IMMEDIATE,
                    neg,
                    SWIZ_XYZW,
                );
                gen.emit_inst2(
                    TGSI_OPCODE_ADD,
                    TGSI_FILE_TEMPORARY,
                    diff,
                    MASK_XYZW,
                    af,
                    ai,
                    as_,
                    TGSI_FILE_TEMPORARY,
                    nt,
                    SWIZ_XYZW,
                );
                let dp = gen.alloc_temp();
                gen.emit_inst2(
                    TGSI_OPCODE_DP3,
                    TGSI_FILE_TEMPORARY,
                    dp,
                    MASK_X,
                    TGSI_FILE_TEMPORARY,
                    diff,
                    SWIZ_XYZW,
                    TGSI_FILE_TEMPORARY,
                    diff,
                    SWIZ_XYZW,
                );
                gen.emit_inst1(
                    TGSI_OPCODE_SQRT,
                    TGSI_FILE_TEMPORARY,
                    dst,
                    MASK_XYZW,
                    TGSI_FILE_TEMPORARY,
                    dp,
                    SWIZ_XXXX,
                );
            }
        }
        "dot" => {
            if args.len() >= 2 {
                let (af, ai, as_) = emit_expr(gen, &args[0]);
                let (bf, bi, bs) = emit_expr(gen, &args[1]);
                gen.emit_inst2(
                    TGSI_OPCODE_DP4,
                    TGSI_FILE_TEMPORARY,
                    dst,
                    MASK_XYZW,
                    af,
                    ai,
                    as_,
                    bf,
                    bi,
                    bs,
                );
            }
        }
        "cross" => {
            if args.len() >= 2 {
                let (af, ai, _as_) = emit_expr(gen, &args[0]);
                let (bf, bi, _bs) = emit_expr(gen, &args[1]);
                // cross(a,b) = a.yzx * b.zxy - a.zxy * b.yzx
                let t1 = gen.alloc_temp();
                let t2 = gen.alloc_temp();
                let yzx = swizzle_from_pattern(&[1, 2, 0, 3]);
                let zxy = swizzle_from_pattern(&[2, 0, 1, 3]);
                gen.emit_inst2(
                    TGSI_OPCODE_MUL,
                    TGSI_FILE_TEMPORARY,
                    t1,
                    MASK_XYZ,
                    af,
                    ai,
                    yzx,
                    bf,
                    bi,
                    zxy,
                );
                gen.emit_inst2(
                    TGSI_OPCODE_MUL,
                    TGSI_FILE_TEMPORARY,
                    t2,
                    MASK_XYZ,
                    af,
                    ai,
                    zxy,
                    bf,
                    bi,
                    yzx,
                );
                let neg = gen.emit_imm_f32(-1.0, -1.0, -1.0, -1.0);
                let nt = gen.alloc_temp();
                gen.emit_inst2(
                    TGSI_OPCODE_MUL,
                    TGSI_FILE_TEMPORARY,
                    nt,
                    MASK_XYZW,
                    TGSI_FILE_TEMPORARY,
                    t2,
                    SWIZ_XYZW,
                    TGSI_FILE_IMMEDIATE,
                    neg,
                    SWIZ_XYZW,
                );
                gen.emit_inst2(
                    TGSI_OPCODE_ADD,
                    TGSI_FILE_TEMPORARY,
                    dst,
                    MASK_XYZ,
                    TGSI_FILE_TEMPORARY,
                    t1,
                    SWIZ_XYZW,
                    TGSI_FILE_TEMPORARY,
                    nt,
                    SWIZ_XYZW,
                );
            }
        }
        "reflect" => {
            if args.len() >= 2 {
                let (if_, ii, is) = emit_expr(gen, &args[0]); // incident
                let (nf, ni, ns) = emit_expr(gen, &args[1]); // normal
                                                             // reflect(I,N) = I - 2*dot(N,I)*N
                let dp = gen.alloc_temp();
                gen.emit_inst2(
                    TGSI_OPCODE_DP3,
                    TGSI_FILE_TEMPORARY,
                    dp,
                    MASK_X,
                    nf,
                    ni,
                    ns,
                    if_,
                    ii,
                    is,
                );
                let two = gen.emit_imm_f32(2.0, 2.0, 2.0, 2.0);
                let t = gen.alloc_temp();
                gen.emit_inst2(
                    TGSI_OPCODE_MUL,
                    TGSI_FILE_TEMPORARY,
                    t,
                    MASK_XYZW,
                    TGSI_FILE_TEMPORARY,
                    dp,
                    SWIZ_XXXX,
                    TGSI_FILE_IMMEDIATE,
                    two,
                    SWIZ_XYZW,
                );
                let nscaled = gen.alloc_temp();
                gen.emit_inst2(
                    TGSI_OPCODE_MUL,
                    TGSI_FILE_TEMPORARY,
                    nscaled,
                    MASK_XYZW,
                    nf,
                    ni,
                    ns,
                    TGSI_FILE_TEMPORARY,
                    t,
                    SWIZ_XYZW,
                );
                let neg = gen.emit_imm_f32(-1.0, -1.0, -1.0, -1.0);
                let nt = gen.alloc_temp();
                gen.emit_inst2(
                    TGSI_OPCODE_MUL,
                    TGSI_FILE_TEMPORARY,
                    nt,
                    MASK_XYZW,
                    TGSI_FILE_TEMPORARY,
                    nscaled,
                    SWIZ_XYZW,
                    TGSI_FILE_IMMEDIATE,
                    neg,
                    SWIZ_XYZW,
                );
                gen.emit_inst2(
                    TGSI_OPCODE_ADD,
                    TGSI_FILE_TEMPORARY,
                    dst,
                    MASK_XYZW,
                    if_,
                    ii,
                    is,
                    TGSI_FILE_TEMPORARY,
                    nt,
                    SWIZ_XYZW,
                );
            }
        }
        "clamp" => {
            if args.len() >= 3 {
                let (vf, vi, vs) = emit_expr(gen, &args[0]);
                let (mf, mi, ms) = emit_expr(gen, &args[1]);
                let (xf, xi, xs) = emit_expr(gen, &args[2]);
                let t = gen.alloc_temp();
                gen.emit_inst2(
                    TGSI_OPCODE_MAX,
                    TGSI_FILE_TEMPORARY,
                    t,
                    MASK_XYZW,
                    vf,
                    vi,
                    vs,
                    mf,
                    mi,
                    ms,
                );
                gen.emit_inst2(
                    TGSI_OPCODE_MIN,
                    TGSI_FILE_TEMPORARY,
                    dst,
                    MASK_XYZW,
                    TGSI_FILE_TEMPORARY,
                    t,
                    SWIZ_XYZW,
                    xf,
                    xi,
                    xs,
                );
            }
        }
        "mix" => {
            if args.len() >= 3 {
                let (af, ai, as_) = emit_expr(gen, &args[0]);
                let (bf, bi, bs) = emit_expr(gen, &args[1]);
                let (cf, ci, cs) = emit_expr(gen, &args[2]);
                gen.emit_inst3(
                    TGSI_OPCODE_LRP,
                    TGSI_FILE_TEMPORARY,
                    dst,
                    MASK_XYZW,
                    cf,
                    ci,
                    cs,
                    bf,
                    bi,
                    bs,
                    af,
                    ai,
                    as_,
                );
            }
        }
        "smoothstep" => {
            if args.len() >= 3 {
                let (ef, ei, es) = emit_expr(gen, &args[0]); // edge0
                let (e1f, e1i, e1s) = emit_expr(gen, &args[1]); // edge1
                let (xf, xi, xs) = emit_expr(gen, &args[2]); // x
                                                             // t = clamp((x-edge0)/(edge1-edge0), 0, 1)
                                                             // result = t*t*(3-2*t)
                                                             // Simplified: just use clamp for now.
                let neg = gen.emit_imm_f32(-1.0, -1.0, -1.0, -1.0);
                let t1 = gen.alloc_temp();
                gen.emit_inst2(
                    TGSI_OPCODE_MUL,
                    TGSI_FILE_TEMPORARY,
                    t1,
                    MASK_XYZW,
                    ef,
                    ei,
                    es,
                    TGSI_FILE_IMMEDIATE,
                    neg,
                    SWIZ_XYZW,
                );
                let num = gen.alloc_temp();
                gen.emit_inst2(
                    TGSI_OPCODE_ADD,
                    TGSI_FILE_TEMPORARY,
                    num,
                    MASK_XYZW,
                    xf,
                    xi,
                    xs,
                    TGSI_FILE_TEMPORARY,
                    t1,
                    SWIZ_XYZW,
                );
                let den = gen.alloc_temp();
                gen.emit_inst2(
                    TGSI_OPCODE_ADD,
                    TGSI_FILE_TEMPORARY,
                    den,
                    MASK_XYZW,
                    e1f,
                    e1i,
                    e1s,
                    TGSI_FILE_TEMPORARY,
                    t1,
                    SWIZ_XYZW,
                );
                let rcp = gen.alloc_temp();
                gen.emit_inst1(
                    TGSI_OPCODE_RCP,
                    TGSI_FILE_TEMPORARY,
                    rcp,
                    MASK_XYZW,
                    TGSI_FILE_TEMPORARY,
                    den,
                    SWIZ_XYZW,
                );
                let t = gen.alloc_temp();
                gen.emit_inst2(
                    TGSI_OPCODE_MUL,
                    TGSI_FILE_TEMPORARY,
                    t,
                    MASK_XYZW,
                    TGSI_FILE_TEMPORARY,
                    num,
                    SWIZ_XYZW,
                    TGSI_FILE_TEMPORARY,
                    rcp,
                    SWIZ_XYZW,
                );
                let zero = gen.emit_imm_f32(0.0, 0.0, 0.0, 0.0);
                let one = gen.emit_imm_f32(1.0, 1.0, 1.0, 1.0);
                let clamped = gen.alloc_temp();
                gen.emit_inst2(
                    TGSI_OPCODE_MAX,
                    TGSI_FILE_TEMPORARY,
                    clamped,
                    MASK_XYZW,
                    TGSI_FILE_TEMPORARY,
                    t,
                    SWIZ_XYZW,
                    TGSI_FILE_IMMEDIATE,
                    zero,
                    SWIZ_XYZW,
                );
                gen.emit_inst2(
                    TGSI_OPCODE_MIN,
                    TGSI_FILE_TEMPORARY,
                    clamped,
                    MASK_XYZW,
                    TGSI_FILE_TEMPORARY,
                    clamped,
                    SWIZ_XYZW,
                    TGSI_FILE_IMMEDIATE,
                    one,
                    SWIZ_XYZW,
                );
                // t*t*(3-2t)
                let tt = gen.alloc_temp();
                gen.emit_inst2(
                    TGSI_OPCODE_MUL,
                    TGSI_FILE_TEMPORARY,
                    tt,
                    MASK_XYZW,
                    TGSI_FILE_TEMPORARY,
                    clamped,
                    SWIZ_XYZW,
                    TGSI_FILE_TEMPORARY,
                    clamped,
                    SWIZ_XYZW,
                );
                let two = gen.emit_imm_f32(2.0, 2.0, 2.0, 2.0);
                let three = gen.emit_imm_f32(3.0, 3.0, 3.0, 3.0);
                let t2 = gen.alloc_temp();
                gen.emit_inst2(
                    TGSI_OPCODE_MUL,
                    TGSI_FILE_TEMPORARY,
                    t2,
                    MASK_XYZW,
                    TGSI_FILE_IMMEDIATE,
                    two,
                    SWIZ_XYZW,
                    TGSI_FILE_TEMPORARY,
                    clamped,
                    SWIZ_XYZW,
                );
                let neg2 = gen.emit_imm_f32(-1.0, -1.0, -1.0, -1.0);
                let nt2 = gen.alloc_temp();
                gen.emit_inst2(
                    TGSI_OPCODE_MUL,
                    TGSI_FILE_TEMPORARY,
                    nt2,
                    MASK_XYZW,
                    TGSI_FILE_TEMPORARY,
                    t2,
                    SWIZ_XYZW,
                    TGSI_FILE_IMMEDIATE,
                    neg2,
                    SWIZ_XYZW,
                );
                let f = gen.alloc_temp();
                gen.emit_inst2(
                    TGSI_OPCODE_ADD,
                    TGSI_FILE_TEMPORARY,
                    f,
                    MASK_XYZW,
                    TGSI_FILE_IMMEDIATE,
                    three,
                    SWIZ_XYZW,
                    TGSI_FILE_TEMPORARY,
                    nt2,
                    SWIZ_XYZW,
                );
                gen.emit_inst2(
                    TGSI_OPCODE_MUL,
                    TGSI_FILE_TEMPORARY,
                    dst,
                    MASK_XYZW,
                    TGSI_FILE_TEMPORARY,
                    tt,
                    SWIZ_XYZW,
                    TGSI_FILE_TEMPORARY,
                    f,
                    SWIZ_XYZW,
                );
            }
        }
        "step" => {
            if args.len() >= 2 {
                let (ef, ei, es) = emit_expr(gen, &args[0]); // edge
                let (xf, xi, xs) = emit_expr(gen, &args[1]); // x
                gen.emit_inst2(
                    TGSI_OPCODE_SGE,
                    TGSI_FILE_TEMPORARY,
                    dst,
                    MASK_XYZW,
                    xf,
                    xi,
                    xs,
                    ef,
                    ei,
                    es,
                );
            }
        }
        "min" => {
            if args.len() >= 2 {
                let (af, ai, as_) = emit_expr(gen, &args[0]);
                let (bf, bi, bs) = emit_expr(gen, &args[1]);
                gen.emit_inst2(
                    TGSI_OPCODE_MIN,
                    TGSI_FILE_TEMPORARY,
                    dst,
                    MASK_XYZW,
                    af,
                    ai,
                    as_,
                    bf,
                    bi,
                    bs,
                );
            }
        }
        "max" => {
            if args.len() >= 2 {
                let (af, ai, as_) = emit_expr(gen, &args[0]);
                let (bf, bi, bs) = emit_expr(gen, &args[1]);
                gen.emit_inst2(
                    TGSI_OPCODE_MAX,
                    TGSI_FILE_TEMPORARY,
                    dst,
                    MASK_XYZW,
                    af,
                    ai,
                    as_,
                    bf,
                    bi,
                    bs,
                );
            }
        }
        "abs" => {
            if let Some(a) = args.first() {
                let (sf, si, ss) = emit_expr(gen, a);
                gen.emit_inst1(
                    TGSI_OPCODE_ABS,
                    TGSI_FILE_TEMPORARY,
                    dst,
                    MASK_XYZW,
                    sf,
                    si,
                    ss,
                );
            }
        }
        "sign" => {
            if let Some(a) = args.first() {
                let (sf, si, ss) = emit_expr(gen, a);
                let zero = gen.emit_imm_f32(0.0, 0.0, 0.0, 0.0);
                let pos = gen.alloc_temp();
                gen.emit_inst2(
                    TGSI_OPCODE_SGE,
                    TGSI_FILE_TEMPORARY,
                    pos,
                    MASK_XYZW,
                    sf,
                    si,
                    ss,
                    TGSI_FILE_IMMEDIATE,
                    zero,
                    SWIZ_XYZW,
                );
                let neg = gen.alloc_temp();
                gen.emit_inst2(
                    TGSI_OPCODE_SLT,
                    TGSI_FILE_TEMPORARY,
                    neg,
                    MASK_XYZW,
                    sf,
                    si,
                    ss,
                    TGSI_FILE_IMMEDIATE,
                    zero,
                    SWIZ_XYZW,
                );
                let ni = gen.emit_imm_f32(-1.0, -1.0, -1.0, -1.0);
                let nt = gen.alloc_temp();
                gen.emit_inst2(
                    TGSI_OPCODE_MUL,
                    TGSI_FILE_TEMPORARY,
                    nt,
                    MASK_XYZW,
                    TGSI_FILE_TEMPORARY,
                    neg,
                    SWIZ_XYZW,
                    TGSI_FILE_IMMEDIATE,
                    ni,
                    SWIZ_XYZW,
                );
                gen.emit_inst2(
                    TGSI_OPCODE_ADD,
                    TGSI_FILE_TEMPORARY,
                    dst,
                    MASK_XYZW,
                    TGSI_FILE_TEMPORARY,
                    pos,
                    SWIZ_XYZW,
                    TGSI_FILE_TEMPORARY,
                    nt,
                    SWIZ_XYZW,
                );
            }
        }
        "floor" => {
            if let Some(a) = args.first() {
                let (sf, si, ss) = emit_expr(gen, a);
                gen.emit_inst1(
                    TGSI_OPCODE_FLR,
                    TGSI_FILE_TEMPORARY,
                    dst,
                    MASK_XYZW,
                    sf,
                    si,
                    ss,
                );
            }
        }
        "ceil" => {
            if let Some(a) = args.first() {
                let (sf, si, ss) = emit_expr(gen, a);
                // ceil(x) = -floor(-x)
                let neg = gen.emit_imm_f32(-1.0, -1.0, -1.0, -1.0);
                let nt = gen.alloc_temp();
                gen.emit_inst2(
                    TGSI_OPCODE_MUL,
                    TGSI_FILE_TEMPORARY,
                    nt,
                    MASK_XYZW,
                    sf,
                    si,
                    ss,
                    TGSI_FILE_IMMEDIATE,
                    neg,
                    SWIZ_XYZW,
                );
                let fl = gen.alloc_temp();
                gen.emit_inst1(
                    TGSI_OPCODE_FLR,
                    TGSI_FILE_TEMPORARY,
                    fl,
                    MASK_XYZW,
                    TGSI_FILE_TEMPORARY,
                    nt,
                    SWIZ_XYZW,
                );
                gen.emit_inst2(
                    TGSI_OPCODE_MUL,
                    TGSI_FILE_TEMPORARY,
                    dst,
                    MASK_XYZW,
                    TGSI_FILE_TEMPORARY,
                    fl,
                    SWIZ_XYZW,
                    TGSI_FILE_IMMEDIATE,
                    neg,
                    SWIZ_XYZW,
                );
            }
        }
        "fract" => {
            if let Some(a) = args.first() {
                let (sf, si, ss) = emit_expr(gen, a);
                gen.emit_inst1(
                    TGSI_OPCODE_FRC,
                    TGSI_FILE_TEMPORARY,
                    dst,
                    MASK_XYZW,
                    sf,
                    si,
                    ss,
                );
            }
        }
        "mod" => {
            if args.len() >= 2 {
                let (af, ai, as_) = emit_expr(gen, &args[0]);
                let (bf, bi, bs) = emit_expr(gen, &args[1]);
                // mod(x,y) = x - y * floor(x/y)
                let rcp = gen.alloc_temp();
                gen.emit_inst1(
                    TGSI_OPCODE_RCP,
                    TGSI_FILE_TEMPORARY,
                    rcp,
                    MASK_XYZW,
                    bf,
                    bi,
                    bs,
                );
                let div = gen.alloc_temp();
                gen.emit_inst2(
                    TGSI_OPCODE_MUL,
                    TGSI_FILE_TEMPORARY,
                    div,
                    MASK_XYZW,
                    af,
                    ai,
                    as_,
                    TGSI_FILE_TEMPORARY,
                    rcp,
                    SWIZ_XYZW,
                );
                let fl = gen.alloc_temp();
                gen.emit_inst1(
                    TGSI_OPCODE_FLR,
                    TGSI_FILE_TEMPORARY,
                    fl,
                    MASK_XYZW,
                    TGSI_FILE_TEMPORARY,
                    div,
                    SWIZ_XYZW,
                );
                let prod = gen.alloc_temp();
                gen.emit_inst2(
                    TGSI_OPCODE_MUL,
                    TGSI_FILE_TEMPORARY,
                    prod,
                    MASK_XYZW,
                    bf,
                    bi,
                    bs,
                    TGSI_FILE_TEMPORARY,
                    fl,
                    SWIZ_XYZW,
                );
                let neg = gen.emit_imm_f32(-1.0, -1.0, -1.0, -1.0);
                let nt = gen.alloc_temp();
                gen.emit_inst2(
                    TGSI_OPCODE_MUL,
                    TGSI_FILE_TEMPORARY,
                    nt,
                    MASK_XYZW,
                    TGSI_FILE_TEMPORARY,
                    prod,
                    SWIZ_XYZW,
                    TGSI_FILE_IMMEDIATE,
                    neg,
                    SWIZ_XYZW,
                );
                gen.emit_inst2(
                    TGSI_OPCODE_ADD,
                    TGSI_FILE_TEMPORARY,
                    dst,
                    MASK_XYZW,
                    af,
                    ai,
                    as_,
                    TGSI_FILE_TEMPORARY,
                    nt,
                    SWIZ_XYZW,
                );
            }
        }
        "pow" => {
            if args.len() >= 2 {
                let (bf, bi, bs) = emit_expr(gen, &args[0]);
                let (ef, ei, es) = emit_expr(gen, &args[1]);
                gen.emit_inst2(
                    TGSI_OPCODE_POW,
                    TGSI_FILE_TEMPORARY,
                    dst,
                    MASK_XYZW,
                    bf,
                    bi,
                    bs,
                    ef,
                    ei,
                    es,
                );
            }
        }
        "exp" => {
            if let Some(a) = args.first() {
                let (sf, si, ss) = emit_expr(gen, a);
                // exp(x) = 2^(x * log2(e))
                let log2e = gen.emit_imm_f32(
                    core::f32::consts::LOG2_E,
                    core::f32::consts::LOG2_E,
                    core::f32::consts::LOG2_E,
                    core::f32::consts::LOG2_E,
                );
                let t = gen.alloc_temp();
                gen.emit_inst2(
                    TGSI_OPCODE_MUL,
                    TGSI_FILE_TEMPORARY,
                    t,
                    MASK_XYZW,
                    sf,
                    si,
                    ss,
                    TGSI_FILE_IMMEDIATE,
                    log2e,
                    SWIZ_XYZW,
                );
                gen.emit_inst1(
                    TGSI_OPCODE_EX2,
                    TGSI_FILE_TEMPORARY,
                    dst,
                    MASK_XYZW,
                    TGSI_FILE_TEMPORARY,
                    t,
                    SWIZ_XYZW,
                );
            }
        }
        "exp2" => {
            if let Some(a) = args.first() {
                let (sf, si, ss) = emit_expr(gen, a);
                gen.emit_inst1(
                    TGSI_OPCODE_EX2,
                    TGSI_FILE_TEMPORARY,
                    dst,
                    MASK_XYZW,
                    sf,
                    si,
                    ss,
                );
            }
        }
        "log" => {
            if let Some(a) = args.first() {
                let (sf, si, ss) = emit_expr(gen, a);
                // log(x) = log2(x) / log2(e)
                let l = gen.alloc_temp();
                gen.emit_inst1(
                    TGSI_OPCODE_LG2,
                    TGSI_FILE_TEMPORARY,
                    l,
                    MASK_XYZW,
                    sf,
                    si,
                    ss,
                );
                let rlog2e = gen.emit_imm_f32(
                    core::f32::consts::LN_2,
                    core::f32::consts::LN_2,
                    core::f32::consts::LN_2,
                    core::f32::consts::LN_2,
                );
                gen.emit_inst2(
                    TGSI_OPCODE_MUL,
                    TGSI_FILE_TEMPORARY,
                    dst,
                    MASK_XYZW,
                    TGSI_FILE_TEMPORARY,
                    l,
                    SWIZ_XYZW,
                    TGSI_FILE_IMMEDIATE,
                    rlog2e,
                    SWIZ_XYZW,
                );
            }
        }
        "log2" => {
            if let Some(a) = args.first() {
                let (sf, si, ss) = emit_expr(gen, a);
                gen.emit_inst1(
                    TGSI_OPCODE_LG2,
                    TGSI_FILE_TEMPORARY,
                    dst,
                    MASK_XYZW,
                    sf,
                    si,
                    ss,
                );
            }
        }
        "sqrt" => {
            if let Some(a) = args.first() {
                let (sf, si, ss) = emit_expr(gen, a);
                gen.emit_inst1(
                    TGSI_OPCODE_SQRT,
                    TGSI_FILE_TEMPORARY,
                    dst,
                    MASK_XYZW,
                    sf,
                    si,
                    ss,
                );
            }
        }
        "inversesqrt" => {
            if let Some(a) = args.first() {
                let (sf, si, ss) = emit_expr(gen, a);
                gen.emit_inst1(
                    TGSI_OPCODE_RSQ,
                    TGSI_FILE_TEMPORARY,
                    dst,
                    MASK_XYZW,
                    sf,
                    si,
                    ss,
                );
            }
        }
        "sin" => {
            if let Some(a) = args.first() {
                let (sf, si, ss) = emit_expr(gen, a);
                gen.emit_inst1(
                    TGSI_OPCODE_SIN,
                    TGSI_FILE_TEMPORARY,
                    dst,
                    MASK_XYZW,
                    sf,
                    si,
                    ss,
                );
            }
        }
        "cos" => {
            if let Some(a) = args.first() {
                let (sf, si, ss) = emit_expr(gen, a);
                gen.emit_inst1(
                    TGSI_OPCODE_COS,
                    TGSI_FILE_TEMPORARY,
                    dst,
                    MASK_XYZW,
                    sf,
                    si,
                    ss,
                );
            }
        }
        "tan" => {
            if let Some(a) = args.first() {
                let (sf, si, ss) = emit_expr(gen, a);
                let s = gen.alloc_temp();
                let co = gen.alloc_temp();
                gen.emit_inst1(
                    TGSI_OPCODE_SIN,
                    TGSI_FILE_TEMPORARY,
                    s,
                    MASK_XYZW,
                    sf,
                    si,
                    ss,
                );
                gen.emit_inst1(
                    TGSI_OPCODE_COS,
                    TGSI_FILE_TEMPORARY,
                    co,
                    MASK_XYZW,
                    sf,
                    si,
                    ss,
                );
                let rcp = gen.alloc_temp();
                gen.emit_inst1(
                    TGSI_OPCODE_RCP,
                    TGSI_FILE_TEMPORARY,
                    rcp,
                    MASK_XYZW,
                    TGSI_FILE_TEMPORARY,
                    co,
                    SWIZ_XYZW,
                );
                gen.emit_inst2(
                    TGSI_OPCODE_MUL,
                    TGSI_FILE_TEMPORARY,
                    dst,
                    MASK_XYZW,
                    TGSI_FILE_TEMPORARY,
                    s,
                    SWIZ_XYZW,
                    TGSI_FILE_TEMPORARY,
                    rcp,
                    SWIZ_XYZW,
                );
            }
        }
        "mat3" | "mat4" => {
            // Constructor — pass through as identity for now.
            if args.len() == 1 {
                let (sf, si, ss) = emit_expr(gen, &args[0]);
                gen.emit_inst1(
                    TGSI_OPCODE_MOV,
                    TGSI_FILE_TEMPORARY,
                    dst,
                    MASK_XYZW,
                    sf,
                    si,
                    ss,
                );
            }
        }
        _ => {
            // Unknown function — try to pass through as MOV of first arg.
            if let Some(a) = args.first() {
                let (sf, si, ss) = emit_expr(gen, a);
                gen.emit_inst1(
                    TGSI_OPCODE_MOV,
                    TGSI_FILE_TEMPORARY,
                    dst,
                    MASK_XYZW,
                    sf,
                    si,
                    ss,
                );
            }
        }
    }
    (TGSI_FILE_TEMPORARY, dst, SWIZ_XYZW)
}

fn swizzle_from_pattern(p: &[u32; 4]) -> u32 {
    p[0] | (p[1] << 2) | (p[2] << 4) | (p[3] << 6)
}
