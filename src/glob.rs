//! Shell-style patterns as file filters and Select by Pattern give them.

/// Whether `name` matches `pattern`, `*`, `?` and `[...]` as the shell
/// has them, case aside.
pub fn matches(pattern: &str, name: &str) -> bool {
    let chars = |text: &str| text.to_lowercase().chars().collect::<Vec<_>>();
    glob_match(&chars(pattern), &chars(name))
}

/// Shell-style glob with `*`, `?` and `[...]` (what file filters use: a
/// suffix comes as "*.[pP][nN][gG]").
///
/// Everything but `*` takes one character, so on a mismatch only the latest `*` needs to
/// take one more: the pattern comes from the application asking, and trying every split
/// of the name among its stars would let a pattern of a few dozen of them hold the dialog
/// for minutes.
fn glob_match(pat: &[char], text: &[char]) -> bool {
    let (mut p, mut t) = (0, 0);
    // Where the pattern goes on after the latest `*`, and where in the text it took over.
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        let c = text[t];
        let next = match pat.get(p) {
            Some('*') => {
                p += 1;
                star = Some((p, t));
                continue;
            }
            Some('?') => Some(p + 1),
            Some('[') => match glob_class(&pat[p + 1..], c) {
                Some((matched, rest)) => matched.then_some(pat.len() - rest.len()),
                None => (c == '[').then_some(p + 1),
            },
            Some(&x) => (x == c).then_some(p + 1),
            None => None,
        };
        match (next, star) {
            (Some(next), _) => {
                p = next;
                t += 1;
            }
            (None, Some((after, from))) => {
                p = after;
                t = from + 1;
                star = Some((after, t));
            }
            (None, None) => return false,
        }
    }
    pat[p..].iter().all(|&x| x == '*')
}

/// Whether `c` is in the class a `[` opened, `pat` being what follows the `[`, and the
/// pattern after the class; `None` for a `[` that is never closed and stands for itself.
fn glob_class(pat: &[char], c: char) -> Option<(bool, &[char])> {
    let (negated, body) = match pat.first() {
        Some('!' | '^') => (true, &pat[1..]),
        _ => (false, pat),
    };
    // A `]` first is one of the characters, not the end.
    let end = body.iter().skip(1).position(|&x| x == ']')? + 1;
    let set = &body[..end];
    let mut found = false;
    let mut i = 0;
    while i < set.len() {
        if i + 2 < set.len() && set[i + 1] == '-' {
            found |= (set[i]..=set[i + 2]).contains(&c);
            i += 3;
        } else {
            found |= set[i] == c;
            i += 1;
        }
    }
    Some((found != negated, &body[end + 1..]))
}

#[cfg(test)]
mod tests;
