//! The expression language used inside `{{ ... }}` in node settings.
//!
//!   {{ $json.total * 1.2 }}        {{ $json.name.upper() }}       {{ $node["Get user"].json.email }}
//!   {{ $json.age >= 18 ? "adult" : "minor" }}      {{ $json.tags.join(", ") }}     {{ $json.note ?? "none" }}
//!
//! A setting that is exactly one `{{ }}` keeps the value's type (number, list, object);
//! anything else becomes text with each `{{ }}` filled in.
use serde_json::{json, Map, Value};

pub trait Scope {
    /// A `$name` variable.
    fn var(&self, name: &str) -> Value;
    /// `$("Node name")`.
    fn node(&self, name: &str) -> Value;
    /// `$secret.NAME`: a secret from JoyCreate's Vault or Joy Flow's own saved secrets.
    fn secret(&self, _name: &str) -> Result<String, String> {
        Err("secrets can't be read here".into())
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Num(f64),
    Str(String),
    Ident(String),
    Var(String),
    Op(&'static str),
    End,
}

const OPS: [&str; 30] = ["===", "!==", "??", "==", "!=", "<=", ">=", "&&", "||", "+", "-", "*", "/", "%", "<", ">", "!", "?", ":", ".", ",", "(", ")", "[", "]", "{", "}", "|", "=", ";"];

fn lex(src: &str) -> Result<Vec<Tok>, String> {
    let c: Vec<char> = src.chars().collect();
    let mut i = 0;
    let mut out = Vec::new();
    while i < c.len() {
        let ch = c[i];
        if ch.is_whitespace() {
            i += 1;
        } else if ch.is_ascii_digit() || (ch == '.' && i + 1 < c.len() && c[i + 1].is_ascii_digit() && !matches!(out.last(), Some(Tok::Ident(_)) | Some(Tok::Var(_)) | Some(Tok::Op(")")) | Some(Tok::Op("]")))) {
            let s = i;
            while i < c.len() && (c[i].is_ascii_digit() || c[i] == '.' || c[i] == 'e' || c[i] == 'E' || ((c[i] == '-' || c[i] == '+') && matches!(c[i - 1], 'e' | 'E'))) {
                i += 1;
            }
            let t: String = c[s..i].iter().collect();
            out.push(Tok::Num(t.parse().map_err(|_| format!("'{t}' is not a number"))?));
        } else if ch == '"' || ch == '\'' || ch == '`' {
            let q = ch;
            i += 1;
            let mut s = String::new();
            loop {
                if i >= c.len() {
                    return Err("a text value is missing its closing quote".into());
                }
                if c[i] == q {
                    i += 1;
                    break;
                }
                if c[i] == '\\' && i + 1 < c.len() {
                    i += 1;
                    s.push(match c[i] {
                        'n' => '\n',
                        't' => '\t',
                        'r' => '\r',
                        o => o,
                    });
                } else {
                    s.push(c[i]);
                }
                i += 1;
            }
            out.push(Tok::Str(s));
        } else if ch == '$' || ch.is_alphabetic() || ch == '_' {
            let s = i;
            i += 1;
            while i < c.len() && (c[i].is_alphanumeric() || c[i] == '_') {
                i += 1;
            }
            let t: String = c[s..i].iter().collect();
            out.push(if let Some(v) = t.strip_prefix('$') { Tok::Var(v.to_string()) } else { Tok::Ident(t) });
        } else {
            let rest: String = c[i..(i + 3).min(c.len())].iter().collect();
            match OPS.iter().find(|o| rest.starts_with(**o)) {
                Some(o) => {
                    out.push(Tok::Op(o));
                    i += o.len();
                }
                None => return Err(format!("'{ch}' is not understood here")),
            }
        }
    }
    out.push(Tok::End);
    Ok(out)
}

struct P<'a> {
    t: Vec<Tok>,
    i: usize,
    scope: &'a dyn Scope,
    /// False while skipping the side of `? :`, `&&`, `||`, `??` that isn't taken.
    live: bool,
}

impl<'a> P<'a> {
    fn peek(&self) -> &Tok {
        &self.t[self.i]
    }
    fn next(&mut self) -> Tok {
        let t = self.t[self.i].clone();
        if self.i < self.t.len() - 1 {
            self.i += 1;
        }
        t
    }
    fn is(&self, op: &str) -> bool {
        matches!(self.peek(), Tok::Op(o) if *o == op)
    }
    fn eat(&mut self, op: &str) -> bool {
        if self.is(op) {
            self.i += 1;
            true
        } else {
            false
        }
    }
    fn want(&mut self, op: &str) -> Result<(), String> {
        if self.eat(op) {
            Ok(())
        } else {
            Err(format!("expected '{op}' but found {}", show(self.peek())))
        }
    }

    fn ternary(&mut self) -> Result<Value, String> {
        let c = self.coalesce()?;
        if self.eat("?") {
            let was = self.live;
            let yes = truthy(&c);
            self.live = was && yes;
            let a = self.ternary()?;
            self.want(":")?;
            self.live = was && !yes;
            let b = self.ternary()?;
            self.live = was;
            return Ok(if yes { a } else { b });
        }
        Ok(c)
    }
    fn coalesce(&mut self) -> Result<Value, String> {
        let mut a = self.or()?;
        while self.eat("??") {
            let was = self.live;
            self.live = was && a.is_null();
            let b = self.or()?;
            self.live = was;
            if a.is_null() {
                a = b;
            }
        }
        Ok(a)
    }
    fn or(&mut self) -> Result<Value, String> {
        let mut a = self.and()?;
        while self.eat("||") {
            let was = self.live;
            self.live = was && !truthy(&a);
            let b = self.and()?;
            self.live = was;
            if !truthy(&a) {
                a = b;
            }
        }
        Ok(a)
    }
    fn and(&mut self) -> Result<Value, String> {
        let mut a = self.equal()?;
        while self.eat("&&") {
            let was = self.live;
            self.live = was && truthy(&a);
            let b = self.equal()?;
            self.live = was;
            if truthy(&a) {
                a = b;
            }
        }
        Ok(a)
    }
    fn equal(&mut self) -> Result<Value, String> {
        let mut a = self.compare()?;
        loop {
            let ne = if self.eat("==") || self.eat("===") {
                false
            } else if self.eat("!=") || self.eat("!==") {
                true
            } else {
                return Ok(a);
            };
            let b = self.compare()?;
            a = Value::Bool(loose_eq(&a, &b) != ne);
        }
    }
    fn compare(&mut self) -> Result<Value, String> {
        let mut a = self.add()?;
        loop {
            let op = ["<=", ">=", "<", ">"].into_iter().find(|o| self.is(o));
            let Some(op) = op else { return Ok(a) };
            self.i += 1;
            let b = self.add()?;
            let ord = compare(&a, &b);
            a = Value::Bool(match (op, ord) {
                (_, None) => false,
                ("<", Some(o)) => o.is_lt(),
                (">", Some(o)) => o.is_gt(),
                ("<=", Some(o)) => o.is_le(),
                (_, Some(o)) => o.is_ge(),
            });
        }
    }
    fn add(&mut self) -> Result<Value, String> {
        let mut a = self.mul()?;
        loop {
            if self.eat("+") {
                let b = self.mul()?;
                a = match (&a, &b) {
                    (Value::Number(_), Value::Number(_)) => num(as_f64(&a) + as_f64(&b)),
                    (Value::Array(x), Value::Array(y)) => Value::Array(x.iter().chain(y.iter()).cloned().collect()),
                    (Value::Null, Value::Number(_)) | (Value::Number(_), Value::Null) => num(as_f64(&a) + as_f64(&b)),
                    _ => Value::String(text(&a) + &text(&b)),
                };
            } else if self.eat("-") {
                let b = self.mul()?;
                a = num(self.n(&a)? - self.n(&b)?);
            } else {
                return Ok(a);
            }
        }
    }
    fn n(&self, v: &Value) -> Result<f64, String> {
        if !self.live {
            return Ok(0.0);
        }
        to_number(v).ok_or_else(|| format!("{} is not a number", short(v)))
    }
    fn mul(&mut self) -> Result<Value, String> {
        let mut a = self.unary()?;
        loop {
            let op = ["*", "/", "%"].into_iter().find(|o| self.is(o));
            let Some(op) = op else { return Ok(a) };
            self.i += 1;
            let b = self.unary()?;
            let (x, y) = (self.n(&a)?, self.n(&b)?);
            if self.live && op != "*" && y == 0.0 {
                return Err("can't divide by zero".into());
            }
            a = num(match op {
                "*" => x * y,
                "/" => x / if y == 0.0 { 1.0 } else { y },
                _ => x % if y == 0.0 { 1.0 } else { y },
            });
        }
    }
    fn unary(&mut self) -> Result<Value, String> {
        if self.eat("!") {
            let v = self.unary()?;
            return Ok(Value::Bool(!truthy(&v)));
        }
        if self.eat("-") {
            let v = self.unary()?;
            return Ok(num(-self.n(&v)?));
        }
        self.postfix()
    }
    fn args(&mut self) -> Result<Vec<Value>, String> {
        let mut a = Vec::new();
        if self.eat(")") {
            return Ok(a);
        }
        loop {
            a.push(self.ternary()?);
            if self.eat(")") {
                return Ok(a);
            }
            self.want(",")?;
        }
    }
    fn postfix(&mut self) -> Result<Value, String> {
        let mut v = self.primary()?;
        loop {
            if self.eat(".") {
                let name = match self.next() {
                    Tok::Ident(n) => n,
                    Tok::Num(n) => {
                        v = index(&v, &num(n));
                        continue;
                    }
                    t => return Err(format!("expected a name after '.', found {}", show(&t))),
                };
                if self.eat("(") {
                    let a = self.args()?;
                    v = if self.live { method(&v, &name, &a)? } else { Value::Null };
                } else {
                    v = match (&v, name.as_str()) {
                        (Value::Array(a), "length") => json!(a.len()),
                        (Value::String(s), "length") => json!(s.chars().count()),
                        (Value::Object(o), _) => o.get(&name).cloned().unwrap_or(Value::Null),
                        _ => Value::Null,
                    };
                }
            } else if self.eat("[") {
                let k = self.ternary()?;
                self.want("]")?;
                v = index(&v, &k);
            } else {
                return Ok(v);
            }
        }
    }
    fn primary(&mut self) -> Result<Value, String> {
        match self.next() {
            Tok::Num(n) => Ok(num(n)),
            Tok::Str(s) => Ok(Value::String(s)),
            Tok::Var(v) if v.is_empty() => {
                // $("Node name")
                self.want("(")?;
                let a = self.args()?;
                Ok(if self.live { self.scope.node(&a.first().map(text).unwrap_or_default()) } else { Value::Null })
            }
            Tok::Var(v) if v == "secret" || v == "secrets" => {
                // $secret.NAME or $secret["NAME"]: read by name, one at a time.
                let name = if self.eat(".") {
                    match self.next() {
                        Tok::Ident(n) => n,
                        t => return Err(format!("name the secret: $secret.NAME (found {})", show(&t))),
                    }
                } else if self.eat("[") {
                    let k = text(&self.ternary()?);
                    self.want("]")?;
                    k
                } else {
                    return Err("name the secret: $secret.NAME".into());
                };
                if self.live {
                    self.scope.secret(&name).map(Value::String)
                } else {
                    Ok(Value::Null)
                }
            }
            Tok::Var(v) => Ok(if self.live { self.scope.var(&v) } else { Value::Null }),
            Tok::Ident(n) => match n.as_str() {
                "true" => Ok(Value::Bool(true)),
                "false" => Ok(Value::Bool(false)),
                "null" | "undefined" => Ok(Value::Null),
                // JavaScript's everyday helpers, as n8n workflows use them:
                // JSON.stringify(x), Math.round(x), Object.keys(x), Date.now() ...
                "JSON" | "Math" | "Object" | "Date" | "Number" | "Array" if matches!(self.peek(), Tok::Op(".")) => {
                    self.want(".")?;
                    let name = match self.next() {
                        Tok::Ident(m) => m,
                        t => return Err(format!("expected a name after '{n}.', found {}", show(&t))),
                    };
                    if !self.eat("(") {
                        return match (n.as_str(), name.as_str()) {
                            ("Math", "PI") => Ok(num(std::f64::consts::PI)),
                            ("Math", "E") => Ok(num(std::f64::consts::E)),
                            _ => Err(format!("{n}.{name} needs ( ) after it")),
                        };
                    }
                    let a = self.args()?;
                    if self.live {
                        js_global(&n, &name, &a)
                    } else {
                        Ok(Value::Null)
                    }
                }
                _ => {
                    if self.eat("(") {
                        let a = self.args()?;
                        if self.live {
                            function(&n, &a)
                        } else {
                            Ok(Value::Null)
                        }
                    } else {
                        Err(format!("'{n}' is not known. Values start with $ (like $json.{n}) and text goes in quotes."))
                    }
                }
            },
            Tok::Op("(") => {
                let v = self.ternary()?;
                self.want(")")?;
                Ok(v)
            }
            Tok::Op("[") => {
                let mut a = Vec::new();
                if !self.eat("]") {
                    loop {
                        a.push(self.ternary()?);
                        if self.eat("]") {
                            break;
                        }
                        self.want(",")?;
                    }
                }
                Ok(Value::Array(a))
            }
            Tok::Op("{") => {
                let mut m = Map::new();
                if !self.eat("}") {
                    loop {
                        let k = match self.next() {
                            Tok::Ident(k) | Tok::Str(k) => k,
                            t => return Err(format!("expected a field name, found {}", show(&t))),
                        };
                        self.want(":")?;
                        m.insert(k, self.ternary()?);
                        if self.eat("}") {
                            break;
                        }
                        self.want(",")?;
                    }
                }
                Ok(Value::Object(m))
            }
            t => Err(format!("{} is not expected here", show(&t))),
        }
    }
}

fn show(t: &Tok) -> String {
    match t {
        Tok::End => "the end".into(),
        Tok::Op(o) => format!("'{o}'"),
        Tok::Num(n) => n.to_string(),
        Tok::Str(s) => format!("\"{s}\""),
        Tok::Ident(s) => format!("'{s}'"),
        Tok::Var(s) => format!("'${s}'"),
    }
}

fn short(v: &Value) -> String {
    let s = v.to_string();
    if s.chars().count() > 40 {
        format!("{}...", s.chars().take(40).collect::<String>())
    } else {
        s
    }
}

pub fn num(f: f64) -> Value {
    if f.is_finite() && f.fract() == 0.0 && f.abs() < 9.0e15 {
        json!(f as i64)
    } else {
        serde_json::Number::from_f64(f).map(Value::Number).unwrap_or(Value::Null)
    }
}

pub fn as_f64(v: &Value) -> f64 {
    to_number(v).unwrap_or(0.0)
}

pub fn to_number(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        Value::Bool(b) => Some(*b as u8 as f64),
        Value::Null => Some(0.0),
        _ => None,
    }
}

/// How a value reads as text: text as it is, everything else as JSON.
pub fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        o => o.to_string(),
    }
}

pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|f| f != 0.0).unwrap_or(false),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// Equal the way a person means it: 5 equals "5", otherwise the same JSON.
pub fn loose_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(_), Value::String(_)) | (Value::String(_), Value::Number(_)) | (Value::Number(_), Value::Number(_)) => match (to_number(a), to_number(b)) {
            (Some(x), Some(y)) => x == y,
            _ => false,
        },
        _ => a == b,
    }
}

pub fn compare(a: &Value, b: &Value) -> Option<std::cmp::Ordering> {
    match (a, b) {
        (Value::String(x), Value::String(y)) => match (x.trim().parse::<f64>(), y.trim().parse::<f64>()) {
            (Ok(p), Ok(q)) => p.partial_cmp(&q),
            _ => Some(x.cmp(y)),
        },
        _ => to_number(a)?.partial_cmp(&to_number(b)?),
    }
}

fn index(v: &Value, k: &Value) -> Value {
    match (v, k) {
        (Value::Array(a), Value::Number(n)) => {
            let i = n.as_f64().unwrap_or(0.0) as i64;
            let i = if i < 0 { a.len() as i64 + i } else { i };
            a.get(i as usize).cloned().unwrap_or(Value::Null)
        }
        (Value::Object(o), k) => o.get(&text(k)).cloned().unwrap_or(Value::Null),
        (Value::String(s), Value::Number(n)) => s.chars().nth({
            let i = n.as_f64().unwrap_or(0.0) as i64;
            (if i < 0 { s.chars().count() as i64 + i } else { i }).max(0) as usize
        }).map(|c| json!(c.to_string())).unwrap_or(Value::Null),
        _ => Value::Null,
    }
}

fn arg(a: &[Value], i: usize) -> Value {
    a.get(i).cloned().unwrap_or(Value::Null)
}

fn method(v: &Value, name: &str, a: &[Value]) -> Result<Value, String> {
    let s = || text(v);
    Ok(match name {
        "upper" | "toUpperCase" => json!(s().to_uppercase()),
        "lower" | "toLowerCase" => json!(s().to_lowercase()),
        "trim" => json!(s().trim()),
        "length" | "len" | "count" => match v {
            Value::Array(x) => json!(x.len()),
            Value::Object(o) => json!(o.len()),
            _ => json!(s().chars().count()),
        },
        "contains" | "includes" => match v {
            Value::Array(x) => json!(x.iter().any(|e| loose_eq(e, &arg(a, 0)))),
            Value::Object(o) => json!(o.contains_key(&text(&arg(a, 0)))),
            _ => json!(s().contains(&text(&arg(a, 0)))),
        },
        "startsWith" => json!(s().starts_with(&text(&arg(a, 0)))),
        "endsWith" => json!(s().ends_with(&text(&arg(a, 0)))),
        "split" => {
            let sep = text(&arg(a, 0));
            if sep.is_empty() {
                json!(s().chars().map(|c| c.to_string()).collect::<Vec<_>>())
            } else {
                json!(s().split(&sep).collect::<Vec<_>>())
            }
        }
        "lines" => json!(s().lines().collect::<Vec<_>>()),
        "join" => match v {
            Value::Array(x) => json!(x.iter().map(text).collect::<Vec<_>>().join(&a.first().map(text).unwrap_or_else(|| ",".into()))),
            _ => json!(s()),
        },
        "replace" | "replaceAll" => json!(s().replace(&text(&arg(a, 0)), &text(&arg(a, 1)))),
        "slice" | "substring" => {
            let len = match v {
                Value::Array(x) => x.len(),
                _ => s().chars().count(),
            } as i64;
            let fix = |n: &Value, d: i64| {
                let i = if n.is_null() { d } else { as_f64(n) as i64 };
                (if i < 0 { len + i } else { i }).clamp(0, len) as usize
            };
            let (from, to) = (fix(&arg(a, 0), 0), fix(&arg(a, 1), len));
            let to = to.max(from);
            match v {
                Value::Array(x) => Value::Array(x[from..to].to_vec()),
                _ => json!(s().chars().skip(from).take(to - from).collect::<String>()),
            }
        }
        "toNumber" | "number" => to_number(v).map(num).ok_or_else(|| format!("{} is not a number", short(v)))?,
        "toString" | "text" => json!(s()),
        "toJson" | "stringify" => json!(v.to_string()),
        "parseJson" | "json" => serde_json::from_str(&s()).map_err(|e| format!("not valid JSON: {e}"))?,
        "keys" => match v {
            Value::Object(o) => json!(o.keys().collect::<Vec<_>>()),
            _ => json!([]),
        },
        "values" => match v {
            Value::Object(o) => Value::Array(o.values().cloned().collect()),
            _ => json!([]),
        },
        "first" => index(v, &json!(0)),
        "last" => index(v, &json!(-1)),
        "reverse" => match v {
            Value::Array(x) => Value::Array(x.iter().rev().cloned().collect()),
            _ => json!(s().chars().rev().collect::<String>()),
        },
        "sum" | "min" | "max" | "average" => match v {
            Value::Array(x) => function(name, x)?,
            _ => v.clone(),
        },
        "pluck" | "field" => match v {
            Value::Array(x) => Value::Array(x.iter().map(|e| index(e, &arg(a, 0))).collect()),
            _ => index(v, &arg(a, 0)),
        },
        "unique" => match v {
            Value::Array(x) => {
                let mut out: Vec<Value> = Vec::new();
                for e in x {
                    if !out.contains(e) {
                        out.push(e.clone());
                    }
                }
                Value::Array(out)
            }
            _ => v.clone(),
        },
        "round" => {
            let p = 10f64.powi(as_f64(&arg(a, 0)) as i32);
            num((as_f64(v) * p).round() / p)
        }
        "floor" => num(as_f64(v).floor()),
        "ceil" => num(as_f64(v).ceil()),
        "abs" => num(as_f64(v).abs()),
        "fixed" | "toFixed" => json!(format!("{:.*}", as_f64(&arg(a, 0)) as usize, as_f64(v))),
        "isEmpty" => json!(match v {
            Value::Null => true,
            Value::String(x) => x.trim().is_empty(),
            Value::Array(x) => x.is_empty(),
            Value::Object(x) => x.is_empty(),
            _ => false,
        }),
        "default" | "or" => {
            if v.is_null() || matches!(v, Value::String(x) if x.is_empty()) {
                arg(a, 0)
            } else {
                v.clone()
            }
        }
        "type" => json!(type_name(v)),
        "get" => get_path(v, &text(&arg(a, 0))),
        // ---- text helpers (the same ones JoyCreate's flows have) ----
        "strip_html" | "stripHtml" => json!(strip_html(&s())),
        "truncate" => {
            let n = a.first().and_then(to_number).unwrap_or(100.0).max(0.0) as usize;
            let t = s();
            json!(if t.chars().count() > n { format!("{}\u{2026}", t.chars().take(n).collect::<String>()) } else { t })
        }
        "slug" => {
            let t: String = s().to_lowercase().chars().map(|c| if c.is_alphanumeric() { c } else { '-' }).collect();
            json!(t.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-"))
        }
        "urlencode" | "urlEncode" => json!(url_encode(&s())),
        "matches" => json!(pattern(&text(&arg(a, 0)))?.is_match(&s())),
        "match" => match pattern(&text(&arg(a, 0)))?.captures(&s()) {
            // The first bracketed part when the pattern has one, else the whole match.
            Some(c) => json!(c.get(1).or_else(|| c.get(0)).map(|m| m.as_str()).unwrap_or("")),
            None => Value::Null,
        },
        "matchAll" | "match_all" => {
            let re = pattern(&text(&arg(a, 0)))?;
            let t = s();
            json!(re.captures_iter(&t).map(|c| c.get(1).or_else(|| c.get(0)).map(|m| m.as_str().to_string()).unwrap_or_default()).collect::<Vec<_>>())
        }
        "replacePattern" | "replace_pattern" => json!(pattern(&text(&arg(a, 0)))?.replace_all(&s(), text(&arg(a, 1)).as_str()).to_string()),
        "parse_json" => serde_json::from_str(&s()).unwrap_or(Value::Null),
        "asNumber" | "as_number" => to_number(v).map(num).unwrap_or(Value::Null),
        "ifEmpty" | "if_empty" => {
            if is_empty(v) {
                arg(a, 0)
            } else {
                v.clone()
            }
        }
        "compact" => match v {
            Value::Array(x) => Value::Array(x.iter().filter(|e| !is_empty(e)).map(|e| if let Value::String(t) = e { json!(t.trim()) } else { e.clone() }).collect()),
            _ => v.clone(),
        },
        // ---- dates: any date in, a date out ----
        "date" => {
            let f = a.first().map(text).unwrap_or_else(|| "%Y-%m-%d".into());
            match crate::clock::parse_any(v) {
                Some(ms) => json!(crate::clock::format(ms, &f)),
                None => json!(s()),
            }
        }
        "addSeconds" | "addMinutes" | "addHours" | "addDays" | "addWeeks" | "add_minutes" => {
            let unit = match name {
                "addSeconds" => 1_000.0,
                "addHours" => 3_600_000.0,
                "addDays" => 86_400_000.0,
                "addWeeks" => 604_800_000.0,
                _ => 60_000.0,
            };
            let ms = crate::clock::parse_any(v).ok_or_else(|| format!("{} is not a date", short(v)))?;
            json!(crate::clock::iso_local(ms + (as_f64(&arg(a, 0)) * unit) as i64))
        }
        "toMs" | "timestamp" => crate::clock::parse_any(v).map(|m| json!(m)).ok_or_else(|| format!("{} is not a date", short(v)))?,
        "format" => json!(crate::clock::format(crate::clock::parse_any(v).filter(|_| v.is_string()).unwrap_or(as_f64(v) as i64), &a.first().map(text).unwrap_or_else(|| "%Y-%m-%d %H:%M:%S".into()))),
        _ => return Err(format!("there is no .{name}()")),
    })
}

pub fn is_empty(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::String(s) => s.trim().is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.is_empty(),
        _ => false,
    }
}

/// A pattern (regular expression) as typed in a setting.
pub fn pattern(p: &str) -> Result<regex_lite::Regex, String> {
    regex_lite::Regex::new(p).map_err(|e| format!("the pattern {p} isn't valid: {e}"))
}

/// The words of a web page without its tags, scripts and styles.
pub fn strip_html(html: &str) -> String {
    static RE: std::sync::OnceLock<(regex_lite::Regex, regex_lite::Regex)> = std::sync::OnceLock::new();
    let (scripts, tags) = RE.get_or_init(|| (regex_lite::Regex::new(r"(?is)<(script|style)[^>]*>.*?</(script|style)>").unwrap(), regex_lite::Regex::new(r"(?s)<[^>]*>").unwrap()));
    let t = scripts.replace_all(html, " ");
    let t = tags.replace_all(&t, " ");
    let t = t.replace("&nbsp;", " ").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&amp;", "&");
    t.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "empty",
        Value::Bool(_) => "yes/no",
        Value::Number(_) => "number",
        Value::String(_) => "text",
        Value::Array(_) => "list",
        Value::Object(_) => "object",
    }
}

fn function(name: &str, a: &[Value]) -> Result<Value, String> {
    let nums = || a.iter().filter_map(to_number).collect::<Vec<f64>>();
    Ok(match name {
        "now" => json!(crate::clock::now_ms()),
        "iso" => json!(crate::clock::iso(if a.is_empty() { crate::clock::now_ms() } else { as_f64(&a[0]) as i64 })),
        "fromIso" | "date" => crate::clock::parse_iso(&text(&arg(a, 0))).map(|m| json!(m)).ok_or("not a date like 2026-01-31T10:00:00Z")?,
        "formatDate" => json!(crate::clock::format(as_f64(&arg(a, 0)) as i64, &a.get(1).map(text).unwrap_or_else(|| "%Y-%m-%d %H:%M:%S".into()))),
        "uuid" => json!(crate::store::new_id("")),
        "random" => json!(crate::store::random_u64() as f64 / u64::MAX as f64),
        "randomInt" => {
            let (lo, hi) = (as_f64(&arg(a, 0)) as i64, as_f64(&arg(a, 1)) as i64);
            json!(lo + (crate::store::random_u64() % ((hi - lo).max(0) as u64 + 1)) as i64)
        }
        "min" => nums().into_iter().reduce(f64::min).map(num).unwrap_or(Value::Null),
        "max" => nums().into_iter().reduce(f64::max).map(num).unwrap_or(Value::Null),
        "sum" => num(nums().iter().sum()),
        "average" => {
            let n = nums();
            if n.is_empty() {
                Value::Null
            } else {
                num(n.iter().sum::<f64>() / n.len() as f64)
            }
        }
        "len" => method(&arg(a, 0), "length", &[])?,
        "text" | "str" => json!(text(&arg(a, 0))),
        "number" => method(&arg(a, 0), "toNumber", &[])?,
        "json" => method(&arg(a, 0), "parseJson", &[])?,
        "if" => {
            if truthy(&arg(a, 0)) {
                arg(a, 1)
            } else {
                arg(a, 2)
            }
        }
        "addMinutes" | "addHours" | "addDays" => method(&arg(a, 0), name, &a[1.min(a.len())..])?,
        "sha256" => json!(hex(ring::digest::digest(&ring::digest::SHA256, text(&arg(a, 0)).as_bytes()).as_ref())),
        "base64" => json!(b64(text(&arg(a, 0)).as_bytes())),
        "base64Decode" => json!(String::from_utf8_lossy(&unb64(&text(&arg(a, 0))).ok_or("not base64")?).to_string()),
        "urlEncode" => json!(url_encode(&text(&arg(a, 0)))),
        "range" => {
            let (lo, hi) = if a.len() > 1 { (as_f64(&a[0]) as i64, as_f64(&a[1]) as i64) } else { (0, as_f64(&arg(a, 0)) as i64) };
            if hi - lo > 100_000 {
                return Err("range() is limited to 100,000 numbers".into());
            }
            json!((lo..hi).collect::<Vec<_>>())
        }
        // JavaScript names for the same things.
        "String" => json!(text(&arg(a, 0))),
        "Number" | "parseFloat" => to_number(&arg(a, 0)).map(num).unwrap_or(Value::Null),
        "parseInt" => to_number(&arg(a, 0)).map(|f| num(f.trunc())).unwrap_or(Value::Null),
        "Boolean" => json!(truthy(&arg(a, 0))),
        "encodeURIComponent" => json!(url_encode(&text(&arg(a, 0)))),
        "decodeURIComponent" => json!(url_decode(&text(&arg(a, 0)))),
        _ => return Err(format!("there is no {name}()")),
    })
}

/// `JSON.x(...)`, `Math.x(...)`, `Object.x(...)`, `Date.x(...)`, `Number.x(...)`, `Array.x(...)`.
fn js_global(ns: &str, name: &str, a: &[Value]) -> Result<Value, String> {
    let n = |i: usize| as_f64(&arg(a, i));
    let nums = || a.iter().filter_map(to_number).collect::<Vec<f64>>();
    Ok(match (ns, name) {
        ("JSON", "stringify") => {
            let v = arg(a, 0);
            let pretty = a.len() > 2 && !arg(a, 2).is_null();
            json!(if pretty { serde_json::to_string_pretty(&v) } else { serde_json::to_string(&v) }.map_err(|e| e.to_string())?)
        }
        ("JSON", "parse") => serde_json::from_str(&text(&arg(a, 0))).map_err(|e| format!("JSON.parse: {e}"))?,
        ("Math", "round") => num(n(0).round()),
        ("Math", "floor") => num(n(0).floor()),
        ("Math", "ceil") => num(n(0).ceil()),
        ("Math", "trunc") => num(n(0).trunc()),
        ("Math", "abs") => num(n(0).abs()),
        ("Math", "sqrt") => num(n(0).sqrt()),
        ("Math", "pow") => num(n(0).powf(n(1))),
        ("Math", "sign") => num(if n(0) > 0.0 { 1.0 } else if n(0) < 0.0 { -1.0 } else { 0.0 }),
        ("Math", "min") => nums().into_iter().reduce(f64::min).map(num).unwrap_or(Value::Null),
        ("Math", "max") => nums().into_iter().reduce(f64::max).map(num).unwrap_or(Value::Null),
        ("Math", "random") => json!(crate::store::random_u64() as f64 / u64::MAX as f64),
        ("Object", "keys") => json!(arg(a, 0).as_object().map(|o| o.keys().cloned().collect::<Vec<_>>()).unwrap_or_default()),
        ("Object", "values") => json!(arg(a, 0).as_object().map(|o| o.values().cloned().collect::<Vec<_>>()).unwrap_or_default()),
        ("Object", "entries") => json!(arg(a, 0).as_object().map(|o| o.iter().map(|(k, v)| json!([k, v])).collect::<Vec<_>>()).unwrap_or_default()),
        ("Object", "assign") => {
            let mut m = Map::new();
            for v in a {
                if let Some(o) = v.as_object() {
                    m.extend(o.clone());
                }
            }
            Value::Object(m)
        }
        ("Date", "now") => json!(crate::clock::now_ms()),
        ("Number", "isInteger") => json!(to_number(&arg(a, 0)).map(|f| f.fract() == 0.0).unwrap_or(false)),
        ("Number", "parseFloat") => to_number(&arg(a, 0)).map(num).unwrap_or(Value::Null),
        ("Number", "parseInt") => to_number(&arg(a, 0)).map(|f| num(f.trunc())).unwrap_or(Value::Null),
        ("Array", "isArray") => json!(arg(a, 0).is_array()),
        _ => return Err(format!("there is no {ns}.{name}()")),
    })
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn b64(d: &[u8]) -> String {
    let mut s = String::new();
    for c in d.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        s.push(B64[(n >> 18) as usize & 63] as char);
        s.push(B64[(n >> 12) as usize & 63] as char);
        s.push(if c.len() > 1 { B64[(n >> 6) as usize & 63] as char } else { '=' });
        s.push(if c.len() > 2 { B64[n as usize & 63] as char } else { '=' });
    }
    s
}

pub fn unb64(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut acc, mut bits) = (0u32, 0);
    for ch in s.bytes().filter(|b| !b.is_ascii_whitespace() && *b != b'=') {
        let v = match ch {
            b'-' => 62,
            b'_' => 63,
            c => B64.iter().position(|x| *x == c)? as u32,
        };
        acc = acc << 6 | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

/// `%41` and `+` back to text, as decodeURIComponent does (bad escapes are kept as they are).
pub fn url_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Some(v) = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn url_encode(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

/// `a.b[2].c` or `a.b.2.c` inside a value. An empty path is the value itself.
pub fn get_path(v: &Value, path: &str) -> Value {
    let mut cur = v.clone();
    for part in path.split(|c| c == '.' || c == '[' || c == ']').filter(|p| !p.is_empty()) {
        let part = part.trim_matches(|c| c == '"' || c == '\'');
        cur = match &cur {
            Value::Array(_) => match part.parse::<f64>() {
                Ok(n) => index(&cur, &json!(n)),
                Err(_) => Value::Null,
            },
            Value::Object(o) => o.get(part).cloned().unwrap_or(Value::Null),
            _ => Value::Null,
        };
    }
    cur
}

/// Sets `a.b.c` inside an object, making the objects on the way.
pub fn set_path(v: &mut Value, path: &str, new: Value) {
    let parts: Vec<&str> = path.split('.').filter(|p| !p.is_empty()).collect();
    let mut cur = v;
    for (i, part) in parts.iter().enumerate() {
        if !cur.is_object() {
            *cur = json!({});
        }
        let o = cur.as_object_mut().unwrap();
        if i == parts.len() - 1 {
            o.insert(part.to_string(), new);
            return;
        }
        cur = o.entry(part.to_string()).or_insert_with(|| json!({}));
    }
}

pub fn remove_path(v: &mut Value, path: &str) {
    let parts: Vec<&str> = path.split('.').filter(|p| !p.is_empty()).collect();
    let mut cur = v;
    for (i, part) in parts.iter().enumerate() {
        let Some(o) = cur.as_object_mut() else { return };
        if i == parts.len() - 1 {
            o.remove(*part);
            return;
        }
        match o.get_mut(*part) {
            Some(n) => cur = n,
            None => return,
        }
    }
}

/// One expression, without the braces.
pub fn eval(src: &str, scope: &dyn Scope) -> Result<Value, String> {
    let mut p = P { t: lex(src)?, i: 0, scope, live: true };
    let v = p.ternary()?;
    if *p.peek() != Tok::End {
        return Err(format!("{} is not expected here", show(p.peek())));
    }
    Ok(v)
}

/// A setting as typed: text with `{{ }}` parts.
pub fn fill(template: &str, scope: &dyn Scope) -> Result<Value, String> {
    if !template.contains("{{") {
        return Ok(Value::String(template.to_string()));
    }
    let mut out = String::new();
    let mut rest = template;
    let mut parts = 0;
    let mut only: Option<Value> = None;
    while let Some(a) = rest.find("{{") {
        let Some(len) = rest[a..].find("}}") else { break };
        out.push_str(&rest[..a]);
        let src = &rest[a + 2..a + len];
        let v = eval(src, scope).map_err(|e| format!("in {{{{{src}}}}}: {e}"))?;
        out.push_str(&text(&v));
        only = Some(v);
        parts += 1;
        rest = &rest[a + len + 2..];
    }
    out.push_str(rest);
    // Only an expression and nothing around it (not even a line break) keeps its type.
    if parts == 1 && template.starts_with("{{") && template.ends_with("}}") {
        return Ok(only.unwrap());
    }
    Ok(Value::String(out))
}

/// Fills every text inside a setting (objects and lists too).
pub fn fill_value(v: &Value, scope: &dyn Scope) -> Result<Value, String> {
    Ok(match v {
        Value::String(s) => fill(s, scope)?,
        Value::Array(a) => Value::Array(a.iter().map(|e| fill_value(e, scope)).collect::<Result<_, _>>()?),
        Value::Object(o) => {
            let mut m = Map::new();
            for (k, e) in o {
                m.insert(k.clone(), fill_value(e, scope)?);
            }
            Value::Object(m)
        }
        o => o.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    struct S;
    impl Scope for S {
        fn var(&self, n: &str) -> Value {
            match n {
                "json" => json!({"name": "Ann", "age": 30, "tags": ["a", "b"], "deep": {"x": [1, 2, {"y": "z"}]}, "price": "4.50"}),
                "index" => json!(2),
                _ => Value::Null,
            }
        }
        fn node(&self, n: &str) -> Value {
            json!({"json": {"from": n}})
        }
    }
    fn e(s: &str) -> Value {
        eval(s, &S).unwrap()
    }
    #[test]
    fn sums_and_text() {
        assert_eq!(e("1 + 2 * 3"), json!(7));
        assert_eq!(e("(1 + 2) * 3 / 2"), json!(4.5));
        assert_eq!(e("'a' + 1"), json!("a1"));
        assert_eq!(e("$json.price * 2"), json!(9));
        assert_eq!(e("-$json.age % 7"), json!(-2));
        assert!(eval("1 / 0", &S).is_err());
    }
    #[test]
    fn paths_and_methods() {
        assert_eq!(e("$json.name.upper()"), json!("ANN"));
        assert_eq!(e("$json.deep.x[2].y"), json!("z"));
        assert_eq!(e("$json['deep'].x[-1].y"), json!("z"));
        assert_eq!(e("$json.tags.join('-')"), json!("a-b"));
        assert_eq!(e("$json.tags.length + $json.name.length"), json!(5));
        assert_eq!(e("$json.missing.deeper ?? 'none'"), json!("none"));
        assert_eq!(e("$('Get user').json.from"), json!("Get user"));
        assert_eq!(e("'a,b,c'.split(',').reverse().first()"), json!("c"));
        assert_eq!(e("[3,1,2].max() + sum(1,2)"), json!(6));
        assert_eq!(e("{a: 1, 'b': [2]}.keys().length"), json!(2));
        assert_eq!(e("'hello'.slice(1, -1)"), json!("ell"));
    }
    #[test]
    fn choices() {
        assert_eq!(e("$json.age >= 18 ? 'adult' : 'minor'"), json!("adult"));
        assert_eq!(e("$json.age == '30' && !$json.gone"), json!(true));
        assert_eq!(e("$json.gone || 'x'"), json!("x"));
        // The side not taken is not worked out.
        assert_eq!(e("true ? 1 : 1 / 0"), json!(1));
        assert_eq!(e("false && nothing()"), json!(false));
        assert_eq!(e("'b' > 'a' && '10' > '9'"), json!(true));
    }
    #[test]
    fn templates() {
        assert_eq!(fill("Hi {{ $json.name }}, item {{ $index + 1 }}", &S).unwrap(), json!("Hi Ann, item 3"));
        assert_eq!(fill("{{ $json.tags }}", &S).unwrap(), json!(["a", "b"]));
        assert_eq!(fill("plain", &S).unwrap(), json!("plain"));
        assert!(fill("{{ $json. }}", &S).is_err());
        assert_eq!(fill_value(&json!({"a": ["{{ 1 + 1 }}"]}), &S).unwrap(), json!({"a": [2]}));
    }
    #[test]
    fn path_helpers() {
        let mut v = json!({});
        set_path(&mut v, "a.b.c", json!(1));
        assert_eq!(get_path(&v, "a.b.c"), json!(1));
        remove_path(&mut v, "a.b.c");
        assert_eq!(v, json!({"a": {"b": {}}}));
        assert_eq!(unb64(&b64(b"hello!")).unwrap(), b"hello!");
    }

    #[test]
    fn javascript_helpers_n8n_workflows_use() {
        assert_eq!(e("JSON.stringify($json.tags)"), json!("[\"a\",\"b\"]"));
        assert_eq!(e("JSON.parse('{\"a\":1}').a"), json!(1));
        assert_eq!(e("Math.round(2.6) + Math.floor(1.9) + Math.ceil(0.1)"), json!(5));
        assert_eq!(e("Math.max(1, 7, 3)"), json!(7));
        assert_eq!(e("Math.abs(-2) * Math.pow(2, 3)"), json!(16));
        assert_eq!(e("String($json.age) + '!'"), json!("30!"));
        assert_eq!(e("Number($json.price) * 2"), json!(9));
        assert_eq!(e("parseInt('42.9')"), json!(42));
        assert_eq!(e("Object.keys($json.deep)"), json!(["x"]));
        assert_eq!(e("Array.isArray($json.tags)"), json!(true));
        assert_eq!(e("encodeURIComponent('a b')"), json!("a%20b"));
        assert_eq!(e("decodeURIComponent('a%20b%')"), json!("a b%"));
        assert!(e("Date.now()").as_f64().unwrap() > 1.7e12);
        assert!(eval("Math.nope(1)", &S).is_err());
    }
}
