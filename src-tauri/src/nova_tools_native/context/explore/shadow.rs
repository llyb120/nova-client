//! Narrow negative proof for compact overlapping TS/JS and Rust imports.
//!
//! This is deliberately not a language resolver. Only a completely bounded,
//! uniquely selected function and plain lexical bindings can disqualify a
//! generic name match. Unknown syntax retains the existing resolver.
#[derive(Debug)]
pub(super) struct Binding {
    name: String,
    declaration: (usize, usize),
    scope: (usize, usize),
}
impl Binding {
    pub(super) fn name(&self) -> &str {
        &self.name
    }
    pub(super) fn shadows(&self, name: &str, offset: usize) -> bool {
        self.name == name
            && ((self.declaration.0..self.declaration.1).contains(&offset)
                || (self.scope.0..self.scope.1).contains(&offset))
    }
}
#[derive(Clone, Copy)]
struct Token<'a> {
    word: &'a str,
    start: usize,
    end: usize,
}
fn ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || matches!(b, b'_' | b'$')
}
fn ident_part(b: u8) -> bool {
    ident_start(b) || b.is_ascii_digit()
}
fn identifier(s: &str) -> bool {
    s.as_bytes().first().is_some_and(|&b| ident_start(b)) && s.bytes().all(ident_part)
}
fn tokens(code: &str) -> Vec<Token<'_>> {
    let b = code.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i].is_ascii_whitespace() {
            i += 1;
            continue;
        }
        let start = i;
        i += 1;
        if ident_start(b[start]) || b[start].is_ascii_digit() {
            while i < b.len() && ident_part(b[i]) {
                i += 1;
            }
        } else if i < b.len() && matches!(&b[start..i + 1], b"=>" | b"->" | b"::") {
            i += 1;
        }
        out.push(Token {
            word: &code[start..i],
            start,
            end: i,
        });
    }
    out
}
fn pairs(ts: &[Token<'_>]) -> Option<Vec<Option<usize>>> {
    let mut stack = Vec::new();
    let mut links = vec![None; ts.len()];
    for (i, t) in ts.iter().enumerate() {
        match t.word {
            "(" | "[" | "{" => stack.push(i),
            ")" | "]" | "}" => {
                let j = stack.pop()?;
                if !matches!((ts[j].word, t.word), ("(", ")") | ("[", "]") | ("{", "}")) {
                    return None;
                }
                links[j] = Some(i);
                links[i] = Some(j);
            }
            _ => {}
        }
    }
    stack.is_empty().then_some(links)
}
fn add_binding(out: &mut Vec<Binding>, token: Token<'_>, start: usize, end: usize) {
    out.push(Binding {
        name: token.word.to_owned(),
        declaration: (token.start, token.end),
        scope: (start, end),
    });
}

// Recognize just plain named parameters, not patterns, generic type lists or
// nested function-type parameters. The binding token itself is included;
// type/default-expression tokens outside the body are not inferred shadows.
fn parameters(
    ts: &[Token<'_>],
    links: &[Option<usize>],
    lo: usize,
    hi: usize,
    body: usize,
    end: usize,
    rust: bool,
    out: &mut Vec<Binding>,
) {
    let mut start = lo;
    let mut i = lo;
    while i <= hi {
        if i == hi || ts[i].word == "," {
            let mut j = start;
            if rust && j < i && ts[j].word == "mut" {
                j += 1;
            }
            if j < i
                && identifier(ts[j].word)
                && (j + 1 == i || matches!(ts[j + 1].word, ":" | "?" | "="))
            {
                add_binding(out, ts[j], ts[body].end, ts[end].start);
            }
            start = i + 1;
        } else if matches!(ts[i].word, "(" | "[" | "{") {
            let Some(next) = links[i] else {
                return;
            };
            if next >= hi {
                return;
            }
            i = next;
        } else if matches!(ts[i].word, "<" | ">") {
            // A comma in an unknown generic type is not a parameter separator.
            return;
        }
        i += 1;
    }
}
fn arrow_prefix(ts: &[Token<'_>], start: usize) -> bool {
    if start == 0 {
        return false;
    }
    matches!(ts[start - 1].word, "(" | ",")
        || (start >= 3
            && ts[start - 1].word == "="
            && identifier(ts[start - 2].word)
            && matches!(ts[start - 3].word, "const" | "let"))
}

// The caller provides the existing scrubbed code and its corresponding raw
// selected function only. The old scrubber is heuristic (notably template
// and single-quoted JS); don't derive a new lexical proof for unclear input.
pub(super) fn analyze(raw: &str, code: &str, name: &str, rust: bool) -> Vec<Binding> {
    if !code.is_ascii()
        || raw.contains('\x60')
        || raw.contains("/*")
        || code.contains(['\'', '\\', '/'])
    {
        return Vec::new();
    }
    let ts = tokens(code);
    // A macro's token tree is not necessarily a lexical Rust statement.
    if rust
        && ts
            .windows(2)
            .any(|w| w[0].word == "!" && matches!(w[1].word, "(" | "[" | "{"))
    {
        return Vec::new();
    }
    let Some(links) = pairs(&ts) else {
        return Vec::new();
    };
    let Some(decl) = ts.iter().position(|t| t.word == name) else {
        return Vec::new();
    };
    let paren = decl + 1;
    if ts.get(paren).map(|t| t.word) != Some("(") {
        return Vec::new();
    }
    let Some(param_end) = links[paren] else {
        return Vec::new();
    };
    let Some(body) = (param_end + 1..ts.len()).find(|&i| ts[i].word == "{") else {
        return Vec::new();
    };
    let Some(end) = links[body] else {
        return Vec::new();
    };
    // A declaration must own a complete body. Object return types or clipped
    // functions cannot make the first brace into an authoritative scope.
    if end <= body || ts[end + 1..].iter().any(|t| t.word != ";") {
        return Vec::new();
    }
    let mut out = Vec::new();
    parameters(&ts, &links, paren + 1, param_end, body, end, rust, &mut out);
    let mut stack = vec![body];
    for i in body + 1..end {
        let word = ts[i].word;
        let scope = *stack.last().unwrap_or(&body);
        if (word == "let" || (!rust && word == "const"))
            && ts[scope].word == "{"
            && matches!(ts[i - 1].word, "{" | "}" | ";")
        {
            let mut j = i + 1;
            if rust && ts.get(j).is_some_and(|t| t.word == "mut") {
                j += 1;
            }
            // Only a direct simple initialized declaration, not a pattern,
            // for-loop binding, conditional let, macro or type declaration.
            if j + 1 < end && identifier(ts[j].word) && ts[j + 1].word == "=" {
                let mut k = j + 2;
                while k < links[scope].unwrap_or(end) {
                    if ts[k].word == ";" {
                        let start = if rust { ts[k].end } else { ts[scope].end };
                        add_binding(
                            &mut out,
                            ts[j],
                            start,
                            ts[links[scope].unwrap_or(end)].start,
                        );
                        break;
                    }
                    if matches!(ts[k].word, "(" | "[" | "{") {
                        let Some(next) = links[k] else {
                            break;
                        };
                        k = next;
                    } else if matches!(ts[k].word, ")" | "]" | "}") {
                        break;
                    }
                    k += 1;
                }
            }
        } else if !rust && word == "=>" && ts.get(i + 1).is_some_and(|t| t.word == "{") {
            // A block-bodied callback in an actual argument/assignment,
            // e.g. new Promise<boolean>((resolve) => {...}). Its parameter
            // cannot mask a genuine call after the callback's closing brace.
            let b = i + 1;
            if let Some(e) = links[b] {
                if ts[i - 1].word == ")" {
                    if let Some(p) = links[i - 1].filter(|&p| p > body && arrow_prefix(&ts, p)) {
                        parameters(&ts, &links, p + 1, i - 1, b, e, false, &mut out);
                    }
                } else if identifier(ts[i - 1].word) && i > body + 1 && arrow_prefix(&ts, i - 1) {
                    add_binding(&mut out, ts[i - 1], ts[b].end, ts[e].start);
                }
            }
        }
        match word {
            "(" | "[" | "{" => stack.push(i),
            ")" | "]" | "}" => {
                stack.pop();
            }
            _ => {}
        }
    }
    out
}

// A positive proof of an ordinary TS method body is intentionally narrower
// than the existing call-hint scanner. Do not infer a body or receiver from
// a fragment, getter, static/override declaration, or uncertain JS syntax.
fn ts_method_body<'a>(
    raw: &str,
    code: &'a str,
    name: &str,
) -> Option<(Vec<Token<'a>>, Vec<Option<usize>>, usize, usize)> {
    if !code.is_ascii()
        || raw.contains(['\x60', '\''])
        || raw.contains("/*")
        || code.contains(['\\', '/'])
    {
        return None;
    }
    let ts = tokens(code);
    let links = pairs(&ts)?;
    let decl = ts.iter().position(|t| !matches!(t.word, "public" | "private" | "protected" | "async"))?;
    if ts.get(decl)?.word != name || ts.get(decl + 1)?.word != "(" {
        return None;
    }
    let param_end = links.get(decl + 1).copied().flatten()?;
    // TypeScript can explicitly specify a different receiver via a
    // this parameter (including a later default/type expression). Do
    // not infer the class's ordinary instance receiver when it occurs.
    if ts[decl + 2..param_end].iter().any(|t| t.word == "this") {
        return None;
    }
    let body = (param_end + 1..ts.len()).find(|&i| ts[i].word == "{")?;
    let end = links[body]?;
    if end <= body || ts[end + 1..].iter().any(|t| t.word != ";") {
        return None;
    }
    Some((ts, links, body, end))
}

pub(super) fn ordinary_ts_method(raw: &str, code: &str, name: &str) -> bool {
    ts_method_body(raw, code, name).is_some()
}

// Return only literal, selected name-token positions of direct this.name()
// in the method's own ordinary blocks. Other braces (object/class methods,
// callback bodies, unknown expressions) are opaque. An unbound/dynamic
// receiver or an assignment/indirect access to the same member is not a
// positive binding proof. This is source lookup, not runtime dispatch.
pub(super) fn direct_this_calls(raw: &str, code: &str, name: &str) -> Option<Vec<(usize, String)>> {
    let (ts, links, body, end) = ts_method_body(raw, code, name)?;
    if ts[body + 1..end].iter().any(|t| matches!(t.word, "function" | "class" | "eval" | "with")) {
        return None;
    }
    let mut braces = vec![true];
    let mut out = Vec::new();
    let mut uncertain = std::collections::HashSet::new();
    for i in body + 1..end {
        match ts[i].word {
            "{" => {
                let controlled = if ts[i - 1].word == ")" {
                    links[i - 1].and_then(|p| p.checked_sub(1)).is_some_and(|j|
                        matches!(ts[j].word, "if" | "for" | "while" | "switch" | "catch"))
                } else {
                    matches!(ts[i - 1].word, "else" | "try" | "finally" | "do")
                };
                braces.push(braces.last().copied().unwrap_or(false) && controlled);
            }
            "}" => { braces.pop()?; }
            "this" => {
                // A property named this on a different receiver is not this.
                if matches!(ts[i - 1].word, "." | "::") {
                    continue;
                }
                if ts.get(i + 1)?.word != "." || !identifier(ts.get(i + 2)?.word) {
                    return None; // computed/optional receiver or escaped this
                }
                let target = ts[i + 2];
                if ts.get(i + 3)?.word != "(" {
                    uncertain.insert(target.word);
                } else if ts[i - 1].word != "new" && braces.last().copied().unwrap_or(false) {
                    out.push((target.start, target.word.to_owned()));
                }
            }
            _ => {}
        }
    }
    out.retain(|(_, member)| !uncertain.contains(member.as_str()));
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_this_proof_respects_control_blocks_and_opaque_receivers() {
        let src = "async entry(ok: boolean) { if (ok) { this.helper(); } const obj = { call() { this.wrong(); } }; const later = () => { this.opaque(); }; other.this.bad(); this.finalize(); }";
        let calls = direct_this_calls(src, src, "entry").unwrap();
        assert_eq!(calls.iter().map(|(_, n)| n.as_str()).collect::<Vec<_>>(), ["helper", "finalize"]);
        for (pos, name) in calls {
            assert_eq!(&src[pos..pos + name.len()], name);
        }
        assert!(!ordinary_ts_method("static entry() {}", "static entry() {}", "entry"));
        assert!(!ordinary_ts_method("entry(): { x: number } { return obj; }", "entry(): { x: number } { return obj; }", "entry"));
        assert!(!ordinary_ts_method("entry() { this.helper();", "entry() { this.helper();", "entry"));
    }

    #[test]
    fn ordinary_this_proof_rejects_dynamic_or_nested_scope() {
        for src in [
            "entry() { function other() { this.helper(); } other(); }",
            "entry() { let obj = this; obj.helper(); }",
            "entry() { this[helper](); }",
            "entry() { this?.helper(); }",
            "entry(this: Other) { this.helper(); }",
            "entry(this: Own) { this.helper(); }",
        ] {
            assert!(direct_this_calls(src, src, "entry").is_none(), "{src}");
        }
        let src = "entry() { this.helper = other; this.helper(); this.remaining(); }";
        let calls = direct_this_calls(src, src, "entry").unwrap();
        assert_eq!(calls.iter().map(|(_, n)| n.as_str()).collect::<Vec<_>>(), ["remaining"]);
        let src = "entry() { new this.helper(); }";
        assert!(direct_this_calls(src, src, "entry").unwrap().is_empty());
    }
    fn flags(code: &str, name: &str, rust: bool) -> Vec<bool> {
        let bindings = analyze(code, code, "checkout", rust);
        code.match_indices(name)
            .map(|(at, _)| bindings.iter().any(|b| b.shadows(name, at)))
            .collect()
    }
    #[test]
    fn parameters_and_nested_function_types() {
        assert_eq!(
            flags(
                "function checkout(load: () => number) { return load(); }",
                "load",
                false
            ),
            [true, true]
        );
        assert_eq!(
            flags(
                "fn checkout(load: fn() -> u32) -> u32 { load() }",
                "load",
                true
            ),
            [true, true]
        );
    }
    #[test]
    fn locals_do_not_cross_blocks_or_rust_initializer() {
        assert_eq!(
            flags(
                "function checkout() { { const load = () => 1; load(); } return load(); }",
                "load",
                false
            ),
            [true, true, false]
        );
        assert_eq!(
            flags(
                "fn checkout() { load(); let load = load(); load(); }",
                "load",
                true
            ),
            [false, true, false, true]
        );
    }
    #[test]
    fn actual_promise_style_callback_and_outer_call() {
        assert_eq!(flags("async checkout(timeoutMs: number): Promise<boolean> { const done = await new Promise<boolean>((resolve) => { const finish = (ok: boolean) => { resolve(ok); }; finish(true); }); resolve(done); }","resolve",false),[true,true,false]);
    }
    #[test]
    fn unknown_or_clipped_syntax_is_not_negative_proof() {
        assert!(analyze(
            "function checkout(load) { /* x */ load(); }",
            "function checkout(load) { load(); }",
            "checkout",
            false
        )
        .is_empty());
        assert!(analyze(
            "function checkout(load) { load();",
            "function checkout(load) { load();",
            "checkout",
            false
        )
        .is_empty());
        assert!(analyze(
            "function checkout(load) { 'a'; load(); }",
            "function checkout(load) { 'a'; load(); }",
            "checkout",
            false
        )
        .is_empty());
    }
}
