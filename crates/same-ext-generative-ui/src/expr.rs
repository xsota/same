//! A small, total expression language. There are no loops, user functions or
//! host access: every evaluation is bounded by source length, AST depth, a
//! shared step budget and collection/string size limits.

use anyhow::{anyhow, bail, Result};
use serde_json::Value;

pub const MAX_EXPR_BYTES: usize = 1024;
pub const MAX_EXPR_DEPTH: usize = 48;
/// Recursion limit across an expression and every derived value it pulls in.
pub const MAX_EVAL_DEPTH: usize = 96;
pub const MAX_EVAL_STEPS: usize = 100_000;
pub const MAX_ARRAY_LEN: usize = 1000;
pub const MAX_STRING_LEN: usize = 4096;

#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    Literal(Value),
    Var(String),
    Array(Vec<Expr>),
    Index(Box<Expr>, Box<Expr>),
    Unary(&'static str, Box<Expr>),
    Binary(&'static str, Box<Expr>, Box<Expr>),
    Ternary(Box<Expr>, Box<Expr>, Box<Expr>),
    Call(String, Vec<Expr>),
}

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Number(f64),
    Text(String),
    Ident(String),
    Op(&'static str),
}

const OPERATORS: [&str; 24] = [
    "**", "==", "!=", "<=", ">=", "&&", "||", "+", "-", "*", "/", "%", "^", "<", ">", "!", "?",
    ":", "(", ")", "[", "]", ",", ".",
];

fn tokenize(source: &str) -> Result<Vec<Token>> {
    let mut tokens = Vec::new();
    let mut rest = source.trim_start();
    while let Some(first) = rest.chars().next() {
        if first.is_ascii_digit() {
            let mut end = rest
                .find(|c: char| !(c.is_ascii_digit() || c == '.'))
                .unwrap_or(rest.len());
            let tail = &rest.as_bytes()[end..];
            if matches!(tail.first(), Some(b'e' | b'E')) {
                let sign = usize::from(matches!(tail.get(1), Some(b'+' | b'-')));
                let digits = tail[1 + sign..]
                    .iter()
                    .take_while(|b| b.is_ascii_digit())
                    .count();
                if digits > 0 {
                    end += 1 + sign + digits;
                }
            }
            tokens.push(Token::Number(rest[..end].parse()?));
            rest = &rest[end..];
        } else if first.is_alphabetic() || first == '_' {
            let end = rest
                .find(|c: char| !(c.is_alphanumeric() || c == '_'))
                .unwrap_or(rest.len());
            tokens.push(Token::Ident(rest[..end].to_owned()));
            rest = &rest[end..];
        } else if first == '"' || first == '\'' {
            let mut text = String::new();
            let mut chars = rest.char_indices().skip(1);
            let end = loop {
                match chars.next() {
                    Some((i, c)) if c == first => break i + 1,
                    Some((_, '\\')) => match chars.next() {
                        Some((_, 'n')) => text.push('\n'),
                        Some((_, c)) => text.push(c),
                        None => bail!("unterminated string"),
                    },
                    Some((_, c)) => text.push(c),
                    None => bail!("unterminated string"),
                }
            };
            tokens.push(Token::Text(text));
            rest = &rest[end..];
        } else {
            let op = OPERATORS
                .iter()
                .find(|op| rest.starts_with(**op))
                .ok_or_else(|| anyhow!("unexpected character {first:?}"))?;
            tokens.push(Token::Op(op));
            rest = &rest[op.len()..];
        }
        rest = rest.trim_start();
    }
    Ok(tokens)
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    nesting: usize,
}

/// An expression together with the height of its tree.
type Node = (Expr, usize);

fn node(expr: Expr, child_height: usize) -> Result<Node> {
    if child_height >= MAX_EXPR_DEPTH {
        bail!("expression is too deeply nested");
    }
    Ok((expr, child_height + 1))
}

impl Parser {
    fn peek_op(&self) -> Option<&'static str> {
        match self.tokens.get(self.pos) {
            Some(Token::Op(op)) => Some(op),
            _ => None,
        }
    }

    fn eat(&mut self, op: &str) -> bool {
        let found = self.peek_op() == Some(op);
        self.pos += usize::from(found);
        found
    }

    fn expect(&mut self, op: &str) -> Result<()> {
        if !self.eat(op) {
            bail!("expected {op:?}");
        }
        Ok(())
    }

    /// Guards recursion so hostile input cannot overflow the parser's stack.
    fn enter(&mut self) -> Result<()> {
        self.nesting += 1;
        if self.nesting > MAX_EXPR_DEPTH {
            bail!("expression is too deeply nested");
        }
        Ok(())
    }

    fn ternary(&mut self) -> Result<Node> {
        self.enter()?;
        let mut result = self.binary(0)?;
        if self.eat("?") {
            let then = self.ternary()?;
            self.expect(":")?;
            let other = self.ternary()?;
            let height = result.1.max(then.1).max(other.1);
            result = node(
                Expr::Ternary(Box::new(result.0), Box::new(then.0), Box::new(other.0)),
                height,
            )?;
        }
        self.nesting -= 1;
        Ok(result)
    }

    fn binary(&mut self, level: usize) -> Result<Node> {
        const LEVELS: [&[&str]; 6] = [
            &["||"],
            &["&&"],
            &["==", "!="],
            &["<", "<=", ">", ">="],
            &["+", "-"],
            &["*", "/", "%"],
        ];
        let Some(operators) = LEVELS.get(level) else {
            return self.unary();
        };
        let mut left = self.binary(level + 1)?;
        while let Some(op) = self.peek_op().filter(|op| operators.contains(op)) {
            self.pos += 1;
            let right = self.binary(level + 1)?;
            let height = left.1.max(right.1);
            left = node(
                Expr::Binary(op, Box::new(left.0), Box::new(right.0)),
                height,
            )?;
        }
        Ok(left)
    }

    fn unary(&mut self) -> Result<Node> {
        if let Some(op @ ("-" | "!")) = self.peek_op() {
            self.pos += 1;
            self.enter()?;
            let inner = self.unary()?;
            self.nesting -= 1;
            return node(Expr::Unary(op, Box::new(inner.0)), inner.1);
        }
        self.power()
    }

    fn power(&mut self) -> Result<Node> {
        let base = self.postfix()?;
        if self.eat("^") || self.eat("**") {
            self.enter()?;
            let exponent = self.unary()?;
            self.nesting -= 1;
            let height = base.1.max(exponent.1);
            return node(
                Expr::Binary("^", Box::new(base.0), Box::new(exponent.0)),
                height,
            );
        }
        Ok(base)
    }

    fn postfix(&mut self) -> Result<Node> {
        let mut result = self.primary()?;
        loop {
            if self.eat("[") {
                let index = self.ternary()?;
                self.expect("]")?;
                let height = result.1.max(index.1);
                result = node(Expr::Index(Box::new(result.0), Box::new(index.0)), height)?;
            } else {
                return Ok(result);
            }
        }
    }

    fn list(&mut self, close: &str) -> Result<(Vec<Expr>, usize)> {
        let (mut items, mut height) = (Vec::new(), 0);
        while !self.eat(close) {
            let item = self.ternary()?;
            height = height.max(item.1);
            items.push(item.0);
            if !self.eat(",") {
                self.expect(close)?;
                break;
            }
        }
        Ok((items, height))
    }

    fn primary(&mut self) -> Result<Node> {
        let token = self
            .tokens
            .get(self.pos)
            .cloned()
            .ok_or_else(|| anyhow!("unexpected end of expression"))?;
        self.pos += 1;
        match token {
            Token::Number(n) => node(Expr::Literal(number(n)?), 0),
            Token::Text(s) => node(Expr::Literal(Value::String(s)), 0),
            Token::Ident(name) => match name.as_str() {
                "true" => node(Expr::Literal(true.into()), 0),
                "false" => node(Expr::Literal(false.into()), 0),
                "null" => node(Expr::Literal(Value::Null), 0),
                _ if self.eat("(") => {
                    let (args, height) = self.list(")")?;
                    node(Expr::Call(name, args), height)
                }
                _ => node(Expr::Var(name), 0),
            },
            Token::Op("(") => {
                let inner = self.ternary()?;
                self.expect(")")?;
                Ok(inner)
            }
            Token::Op("[") => {
                let (items, height) = self.list("]")?;
                node(Expr::Array(items), height)
            }
            Token::Op(op) => bail!("unexpected {op:?}"),
        }
    }
}

pub fn parse(source: &str) -> Result<Expr> {
    if source.len() > MAX_EXPR_BYTES {
        bail!("expression exceeds {MAX_EXPR_BYTES} bytes");
    }
    let mut parser = Parser {
        tokens: tokenize(source)?,
        pos: 0,
        nesting: 0,
    };
    let (expr, _) = parser.ternary()?;
    if parser.pos != parser.tokens.len() {
        bail!("unexpected input after expression");
    }
    Ok(expr)
}

/// Resolves names that are not bound by `map` / `filter`.
pub trait Scope {
    fn lookup(&mut self, name: &str, budget: &mut Budget) -> Result<Value>;
}

impl Scope for serde_json::Map<String, Value> {
    fn lookup(&mut self, name: &str, _: &mut Budget) -> Result<Value> {
        self.get(name)
            .cloned()
            .ok_or_else(|| anyhow!("unknown name {name:?}"))
    }
}

/// Work remaining across all expressions of one render.
#[derive(Debug)]
pub struct Budget {
    remaining: usize,
    depth: usize,
}

impl Default for Budget {
    fn default() -> Self {
        Self::new(MAX_EVAL_STEPS)
    }
}

impl Budget {
    pub fn new(steps: usize) -> Self {
        Self {
            remaining: steps,
            depth: 0,
        }
    }

    pub fn charge(&mut self, steps: usize) -> Result<()> {
        match self.remaining.checked_sub(steps) {
            Some(left) => {
                self.remaining = left;
                Ok(())
            }
            None => {
                self.remaining = 0;
                bail!("expression step limit exceeded")
            }
        }
    }
}

fn weight(value: &Value) -> usize {
    match value {
        Value::String(s) => 1 + s.len() / 16,
        Value::Array(items) => 1 + items.iter().map(weight).sum::<usize>(),
        _ => 1,
    }
}

/// Converts a finite number to JSON, keeping integral values as integers.
pub fn number(n: f64) -> Result<Value> {
    if !n.is_finite() {
        bail!("result is not a finite number");
    }
    if n.fract() == 0.0 && n.abs() < 9.0e15 {
        return Ok(Value::from(n as i64));
    }
    Ok(Value::from(n))
}

/// Human-readable form used by string interpolation.
pub fn display(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        Value::Number(n) => match n.as_f64() {
            Some(f) if f.fract() != 0.0 => {
                let text = format!("{f:.6}");
                let text = text.trim_end_matches('0').trim_end_matches('.');
                if text == "-0" {
                    "0".into()
                } else {
                    text.into()
                }
            }
            _ => n.to_string(),
        },
        Value::Array(items) => items.iter().map(display).collect::<Vec<_>>().join(", "),
        other => other.to_string(),
    }
}

pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

fn as_number(value: &Value) -> Result<f64> {
    match value {
        Value::Number(n) => n.as_f64().ok_or_else(|| anyhow!("invalid number")),
        Value::Bool(b) => Ok(f64::from(u8::from(*b))),
        _ => bail!("expected a number"),
    }
}

fn as_array(value: Value) -> Result<Vec<Value>> {
    match value {
        Value::Array(items) => Ok(items),
        _ => bail!("expected an array"),
    }
}

fn text(s: String) -> Result<Value> {
    if s.len() > MAX_STRING_LEN {
        bail!("string result is too long");
    }
    Ok(Value::String(s))
}

fn group_thousands(n: f64, decimals: usize) -> String {
    let raw = format!("{:.*}", decimals, n.abs());
    let (int, frac) = raw.split_at(raw.find('.').unwrap_or(raw.len()));
    let mut out = String::new();
    if n < 0.0 && raw.bytes().any(|b| matches!(b, b'1'..=b'9')) {
        out.push('-');
    }
    for (i, c) in int.chars().enumerate() {
        if i > 0 && (int.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out.push_str(frac);
    out
}

struct Evaluator<'a> {
    scope: &'a mut dyn Scope,
    budget: &'a mut Budget,
    locals: Vec<(Value, usize)>,
}

impl Evaluator<'_> {
    fn eval(&mut self, expr: &Expr) -> Result<Value> {
        // Kept in the shared budget: each derived value starts a new evaluator.
        if self.budget.depth >= MAX_EVAL_DEPTH {
            bail!("evaluation is too deeply nested");
        }
        self.budget.depth += 1;
        let result = self.step(expr);
        self.budget.depth -= 1;
        result
    }

    fn step(&mut self, expr: &Expr) -> Result<Value> {
        self.budget.charge(1)?;
        let value = match expr {
            Expr::Literal(v) => v.clone(),
            Expr::Var(name) => match (name.as_str(), self.locals.last()) {
                ("x", Some((x, _))) => x.clone(),
                ("i", Some((_, i))) => Value::from(*i),
                _ => self.scope.lookup(name, self.budget)?,
            },
            Expr::Array(items) => {
                if items.len() > MAX_ARRAY_LEN {
                    bail!("array is too long");
                }
                Value::Array(items.iter().map(|e| self.eval(e)).collect::<Result<_>>()?)
            }
            Expr::Index(target, index) => {
                let target = as_array(self.eval(target)?)?;
                let index = as_number(&self.eval(index)?)?;
                if index < 0.0 || index.fract() != 0.0 {
                    bail!("index must be a non-negative integer");
                }
                target
                    .get(index as usize)
                    .cloned()
                    .ok_or_else(|| anyhow!("index out of range"))?
            }
            Expr::Unary("!", inner) => Value::Bool(!truthy(&self.eval(inner)?)),
            Expr::Unary(_, inner) => number(-as_number(&self.eval(inner)?)?)?,
            Expr::Binary("&&", l, r) => {
                Value::Bool(truthy(&self.eval(l)?) && truthy(&self.eval(r)?))
            }
            Expr::Binary("||", l, r) => {
                Value::Bool(truthy(&self.eval(l)?) || truthy(&self.eval(r)?))
            }
            Expr::Binary(op, l, r) => {
                let (l, r) = (self.eval(l)?, self.eval(r)?);
                self.binary(op, l, r)?
            }
            Expr::Ternary(c, a, b) => {
                if truthy(&self.eval(c)?) {
                    self.eval(a)?
                } else {
                    self.eval(b)?
                }
            }
            Expr::Call(name, args) => self.call(name, args)?,
        };
        // Charging by size bounds the total memory expressions can allocate.
        self.budget.charge(weight(&value) - 1)?;
        Ok(value)
    }

    fn binary(&mut self, op: &str, l: Value, r: Value) -> Result<Value> {
        self.budget.charge(weight(&l) + weight(&r))?;
        match op {
            "==" | "!=" => {
                let equal = match (l.as_f64(), r.as_f64()) {
                    (Some(a), Some(b)) => a == b,
                    _ => l == r,
                };
                Ok(Value::Bool(equal == (op == "==")))
            }
            "+" if l.is_string() || r.is_string() => text(display(&l) + &display(&r)),
            "<" | "<=" | ">" | ">=" => {
                let order = match (&l, &r) {
                    (Value::String(a), Value::String(b)) => a.cmp(b),
                    _ => as_number(&l)?.total_cmp(&as_number(&r)?),
                };
                Ok(Value::Bool(match op {
                    "<" => order.is_lt(),
                    "<=" => order.is_le(),
                    ">" => order.is_gt(),
                    _ => order.is_ge(),
                }))
            }
            _ => {
                let (a, b) = (as_number(&l)?, as_number(&r)?);
                if b == 0.0 && matches!(op, "/" | "%") {
                    bail!("division by zero");
                }
                number(match op {
                    "+" => a + b,
                    "-" => a - b,
                    "*" => a * b,
                    "/" => a / b,
                    "%" => a % b,
                    "^" => a.powf(b),
                    _ => bail!("unknown operator"),
                })
            }
        }
    }

    fn call(&mut self, name: &str, args: &[Expr]) -> Result<Value> {
        let arity = |min: usize, max: usize| -> Result<()> {
            if !(min..=max).contains(&args.len()) {
                bail!("wrong number of arguments for {name}");
            }
            Ok(())
        };
        // Lazy forms first: only the chosen branch or per-element body runs.
        match name {
            "if" => {
                arity(3, 3)?;
                let branch = if truthy(&self.eval(&args[0])?) { 1 } else { 2 };
                return self.eval(&args[branch]);
            }
            "map" | "filter" => {
                arity(2, 2)?;
                let items = as_array(self.eval(&args[0])?)?;
                let mut out = Vec::new();
                for (i, item) in items.into_iter().enumerate() {
                    self.locals.push((item.clone(), i));
                    let result = self.eval(&args[1]);
                    self.locals.pop();
                    let result = result?;
                    if name == "map" {
                        out.push(result);
                    } else if truthy(&result) {
                        out.push(item);
                    }
                }
                return Ok(Value::Array(out));
            }
            _ => {}
        }
        let mut values = args
            .iter()
            .map(|a| self.eval(a))
            .collect::<Result<Vec<_>>>()?;
        let num = |i: usize| -> Result<f64> {
            as_number(values.get(i).ok_or_else(|| anyhow!("missing argument"))?)
        };
        let decimals = |i: usize, default: usize| -> Result<usize> {
            match values.get(i) {
                Some(v) => Ok(as_number(v)?.clamp(0.0, 10.0) as usize),
                None => Ok(default),
            }
        };
        match name {
            "floor" | "ceil" | "sqrt" | "abs" | "sin" | "cos" | "tan" | "exp" => {
                arity(1, 1)?;
                let x = num(0)?;
                number(match name {
                    "floor" => x.floor(),
                    "ceil" => x.ceil(),
                    "sqrt" => x.sqrt(),
                    "abs" => x.abs(),
                    "sin" => x.sin(),
                    "cos" => x.cos(),
                    "tan" => x.tan(),
                    _ => x.exp(),
                })
            }
            "log" => {
                arity(1, 2)?;
                let x = num(0)?;
                number(match values.get(1) {
                    Some(base) => x.log(as_number(base)?),
                    None => x.ln(),
                })
            }
            "round" => {
                arity(1, 2)?;
                let scale = 10f64.powi(decimals(1, 0)? as i32);
                number((num(0)? * scale).round() / scale)
            }
            "clamp" => {
                arity(3, 3)?;
                let (x, lo, hi) = (num(0)?, num(1)?, num(2)?);
                if lo > hi {
                    bail!("clamp bounds are reversed");
                }
                number(x.clamp(lo, hi))
            }
            "min" | "max" | "sum" | "avg" => {
                // Accepts either one array or a list of numbers.
                if values.len() == 1 && values[0].is_array() {
                    values = as_array(values.remove(0))?;
                }
                let numbers = values.iter().map(as_number).collect::<Result<Vec<_>>>()?;
                if numbers.is_empty() && name != "sum" {
                    bail!("{name} of an empty list");
                }
                number(match name {
                    "min" => numbers.into_iter().fold(f64::INFINITY, f64::min),
                    "max" => numbers.into_iter().fold(f64::NEG_INFINITY, f64::max),
                    "sum" => numbers.iter().sum(),
                    _ => numbers.iter().sum::<f64>() / numbers.len() as f64,
                })
            }
            "len" | "count" => {
                arity(1, 1)?;
                Ok(Value::from(match &values[0] {
                    Value::String(s) => s.chars().count(),
                    Value::Array(a) => a.len(),
                    _ => bail!("len expects a string or array"),
                }))
            }
            "range" => {
                arity(1, 3)?;
                let (start, end) = if values.len() == 1 {
                    (0.0, num(0)?)
                } else {
                    (num(0)?, num(1)?)
                };
                let step = if values.len() == 3 { num(2)? } else { 1.0 };
                if step == 0.0 {
                    bail!("range step must not be zero");
                }
                let count = ((end - start) / step).ceil().max(0.0);
                if count > MAX_ARRAY_LEN as f64 {
                    bail!("range is too long");
                }
                Ok(Value::Array(
                    (0..count as usize)
                        .map(|i| number(start + step * i as f64))
                        .collect::<Result<_>>()?,
                ))
            }
            "fixed" => {
                arity(1, 2)?;
                text(format!("{:.*}", decimals(1, 2)?, num(0)?))
            }
            "comma" => {
                arity(1, 2)?;
                text(group_thousands(num(0)?, decimals(1, 0)?))
            }
            "percent" => {
                arity(1, 2)?;
                text(format!("{:.*}%", decimals(1, 0)?, num(0)? * 100.0))
            }
            "str" => {
                arity(1, 1)?;
                text(display(&values[0]))
            }
            "join" => {
                arity(1, 2)?;
                let separator = values.get(1).map_or_else(|| ", ".into(), display);
                let items = as_array(values[0].clone())?;
                let mut out = String::new();
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push_str(&separator);
                    }
                    out.push_str(&display(item));
                    if out.len() > MAX_STRING_LEN {
                        bail!("string result is too long");
                    }
                }
                text(out)
            }
            _ => bail!("unknown function {name:?}"),
        }
    }
}

pub fn eval(expr: &Expr, scope: &mut dyn Scope, budget: &mut Budget) -> Result<Value> {
    Evaluator {
        scope,
        budget,
        locals: Vec::new(),
    }
    .eval(expr)
}

pub fn evaluate(source: &str, scope: &mut dyn Scope, budget: &mut Budget) -> Result<Value> {
    eval(&parse(source)?, scope, budget)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn run(source: &str) -> Result<Value> {
        let mut scope = json!({"n": 10, "a": [1, 2, 3], "name": "x"})
            .as_object()
            .unwrap()
            .clone();
        evaluate(source, &mut scope, &mut Budget::default())
    }

    #[test]
    fn operators_functions_and_formatting() {
        for (source, expected) in [
            ("1 + 2 * 3 - 4 / 2", json!(5)),
            ("7 % 4 + 2 ^ 3 ^ 1 + -2 ** 2", json!(7)),
            ("(1 < 2) && !(3 >= 4) || false", json!(true)),
            ("n > 5 ? 'big' : 'small'", json!("big")),
            ("if(n == 10, n, 1/0)", json!(10)),
            (
                "clamp(15, 0, n) + floor(1.5) + ceil(1.5) + abs(-1)",
                json!(14),
            ),
            (
                "round(2.345, 1) + sqrt(16) + max(a) + min(4, 2)",
                json!(11.3),
            ),
            (
                "sin(0) + cos(0) + tan(0) + log(exp(1)) + log(8, 2)",
                json!(5),
            ),
            ("sum(map(a, x * n)) + len(filter(a, x > 1))", json!(62)),
            ("map(range(3), i * 2)", json!([0, 2, 4])),
            ("avg(a) + a[2]", json!(5)),
            ("comma(1234567.891, 2)", json!("1,234,567.89")),
            (
                "fixed(1/3, 2) + ' ' + percent(0.5) + join(a, '-')",
                json!("0.33 50%1-2-3"),
            ),
        ] {
            assert_eq!(run(source).unwrap(), expected, "{source}");
        }
    }

    #[test]
    fn rejects_unsafe_or_unbounded_input() {
        for source in [
            "1 / 0",
            "5 % 0",
            "sqrt(-1)",
            "log(0)",
            "10 ^ 400",
            "exec('rm')",
            "process.env",
            "missing",
            "range(1000000)",
            "map(range(1000), range(1000))",
            "map(range(1000), map(range(1000), x))",
            "a[99]",
            "1 +",
        ] {
            assert!(run(source).is_err(), "{source}");
        }
        for source in [
            "(".repeat(1000),
            "-".repeat(1000) + "1",
            "1+".repeat(500) + "1",
            "2^".repeat(400) + "1",
            "x".repeat(MAX_EXPR_BYTES + 1),
        ] {
            assert!(parse(&source).is_err());
        }
        let mut budget = Budget::new(10);
        let mut scope = serde_json::Map::new();
        assert!(evaluate("sum(range(100))", &mut scope, &mut budget).is_err());
    }
}
