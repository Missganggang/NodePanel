//! Reads SOCKS5 servers the way providers hand them out.

use super::Socks;
use crate::panel::nodes::valid_host;
use base64::{Engine, prelude::*};

/// What is wrong with a line. The web interface knows these words.
pub type Problem = &'static str;
const FORMAT: Problem = "format";
const NO_PASSWORD: Problem = "no_password";
const HTTP: Problem = "http";
const OTHER_KIND: Problem = "other_kind";

/// One line of a list, with the number it has there.
#[derive(Debug, PartialEq)]
pub struct Parsed {
    pub line: usize,
    pub result: Result<(Socks, String), Problem>,
}

/// Reads a list with one server per line. Empty lines and those that begin with `#` do not count.
pub fn parse(text: &str) -> Vec<Parsed> {
    let lines = text.lines().map(str::trim).enumerate();
    lines
        .filter(|(_, line)| !line.is_empty() && !line.starts_with('#'))
        .map(|(i, line)| Parsed { line: i + 1, result: parse_line(line).and_then(check) })
        .collect()
}

fn check((socks, name): (Socks, String)) -> Result<(Socks, String), Problem> {
    // The protocol has one byte for each length.
    if socks.username.len() > 255 || socks.password.len() > 255 {
        return Err(FORMAT);
    }
    if socks.username.is_empty() != socks.password.is_empty() {
        return Err(NO_PASSWORD);
    }
    let name = name.chars().filter(|c| !c.is_control()).take(64).collect::<String>();
    Ok((socks, name.trim().to_string()))
}

/// A server and the name its line gives it, which may be empty.
fn parse_line(line: &str) -> Result<(Socks, String), Problem> {
    if let Some((kind, rest)) = line.split_once("://") {
        return match kind.to_ascii_lowercase().as_str() {
            "socks" | "socks5" | "socks5h" => url(rest).ok_or_else(|| what_is_wrong(rest)),
            "http" | "https" => Err(HTTP),
            _ => Err(OTHER_KIND),
        };
    }
    // What follows `#` is the name, as in a URL. The rare password with one has to be a URL.
    let (line, name) = line.split_once('#').unwrap_or((line, ""));
    let named = |words: &[&str]| format!("{} {}", words.join(" "), name.trim());
    let words: Vec<&str> = line.split_whitespace().collect();
    if let Some(socks) = with_login(words[0]) {
        return Ok((socks, named(&words[1..])));
    }
    // The parts stand apart from each other: `host port user password`, or `host:port|user|password`.
    let apart = |c: char| c.is_whitespace() || ",;|".contains(c);
    let parts: Vec<&str> = line.split(apart).filter(|p| !p.is_empty()).collect();
    let (address, rest) = match parts[..] {
        [first, ref rest @ ..] if address(first).is_some() => (address(first), rest),
        [host, port, ref rest @ ..] => (address(&format!("{host}:{port}")), rest),
        _ => (None, &parts[..0]),
    };
    let (host, port) = address.ok_or_else(|| what_is_wrong(words[0]))?;
    let (login, rest) = match rest {
        [] => (("", ""), rest),
        [login, rest @ ..] if login.contains(':') => {
            (login.split_once(':').unwrap_or_default(), rest)
        }
        [user, password, rest @ ..] => ((*user, *password), rest),
        [_] => return Err(NO_PASSWORD),
    };
    Ok((Socks::new(host, port, login), named(rest)))
}

/// Tells a login without its second half, as in `host:port:user` or `user@host:port`, from
/// something else altogether.
fn what_is_wrong(text: &str) -> Problem {
    let text = text.split(['#', '/', '?']).next().unwrap_or_default();
    let halves = text.split_once('@').map(|(user, place)| (user, address(place)));
    let user_first = matches!(halves, Some((user, Some(_))) if !user.contains(':'));
    if user_first || with_login(&format!("{text}:x")).is_some() { NO_PASSWORD } else { FORMAT }
}

/// `host:port`, with brackets around an IPv6 address.
fn address(text: &str) -> Option<(String, u16)> {
    let (host, port) = text.rsplit_once(':')?;
    let bare = host.strip_prefix('[').and_then(|h| h.strip_suffix(']'));
    if bare.is_none() && host.contains(':') {
        return None;
    }
    let host = bare.unwrap_or(host).to_lowercase();
    let port = port.parse().ok().filter(|p| *p != 0)?;
    valid_host(&host).then_some((host, port))
}

/// Everything in one piece: `host:port:user:password`, `user:password@host:port`,
/// `host:port@user:password` or `user:password:host:port`.
fn with_login(text: &str) -> Option<Socks> {
    let halves = [text.rsplit_once('@'), text.split_once('@').map(|(a, b)| (b, a))];
    for (login, place) in halves.into_iter().flatten() {
        if let (Some(login), Some((host, port))) = (login.split_once(':'), address(place)) {
            return Some(Socks::new(host, port, login));
        }
    }
    let after_host = if text.starts_with('[') { text.find(']')? + 1 } else { text.find(':')? };
    let rest = text[after_host..].strip_prefix(':')?;
    if let Some((port, login)) = rest.split_once(':')
        && let Some((host, port)) = address(&format!("{}:{port}", &text[..after_host]))
    {
        return login.split_once(':').map(|login| Socks::new(host, port, login));
    }
    let parts: Vec<&str> = text.splitn(3, ':').collect();
    let [user, password, place] = parts[..] else { return None };
    let (host, port) = address(place)?;
    Some(Socks::new(host, port, (user, password)))
}

/// What follows `socks5://`. Some apps hide the login in base64.
fn url(rest: &str) -> Option<(Socks, String)> {
    let (rest, name) = rest.split_once('#').unwrap_or((rest, ""));
    let name = decode(name);
    let (login, place) = match rest.rsplit_once('@') {
        Some((login, place)) => (Some(login), place),
        None => (None, rest),
    };
    let place = place.split(['/', '?']).next()?;
    let Some(login) = login else {
        let socks = match address(place) {
            Some((host, port)) => Socks::new(host, port, ("", "")),
            None => with_login(&hidden(rest)?)?,
        };
        return Some((socks, name));
    };
    let (host, port) = address(place)?;
    let login = if login.contains(':') { login.to_string() } else { hidden(login)? };
    let (user, password) = login.split_once(':')?;
    let login = (decode(user), decode(password));
    Some((Socks::new(host, port, (&login.0, &login.1)), name))
}

fn hidden(text: &str) -> Option<String> {
    let text = decode(text).replace('-', "+").replace('_', "/");
    let bytes = BASE64_STANDARD_NO_PAD.decode(text.trim_end_matches('=')).ok()?;
    String::from_utf8(bytes).ok().filter(|t| t.contains(':'))
}

/// Undoes percent-encoding; whatever is none stays as it is.
fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let code = bytes.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok());
        match code.and_then(|h| u8::from_str_radix(h, 16).ok()).filter(|_| bytes[i] == b'%') {
            Some(byte) => {
                out.push(byte);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(line: &str) -> Result<(Socks, String), Problem> {
        let mut list = parse(line);
        assert_eq!(list.len(), 1, "{line}");
        list.remove(0).result
    }

    #[test]
    fn every_way_providers_write_a_server_is_understood() {
        let anna = Socks::new("203.0.113.9".into(), 1080, ("anna", "s3cret"));
        for line in [
            "203.0.113.9:1080:anna:s3cret",
            "anna:s3cret@203.0.113.9:1080",
            "203.0.113.9:1080@anna:s3cret",
            "anna:s3cret:203.0.113.9:1080",
            "203.0.113.9:1080 anna:s3cret",
            "203.0.113.9 1080 anna s3cret",
            "203.0.113.9\t1080\tanna\ts3cret",
            "203.0.113.9:1080 anna s3cret",
            "203.0.113.9,1080,anna,s3cret",
            "203.0.113.9:1080|anna|s3cret",
            "203.0.113.9 | 1080 | anna | s3cret",
            "socks5://anna:s3cret@203.0.113.9:1080",
            "SOCKS5H://anna:s3cret@203.0.113.9:1080/",
            "socks://YW5uYTpzM2NyZXQ=@203.0.113.9:1080",
            "socks://YW5uYTpzM2NyZXRAMjAzLjAuMTEzLjk6MTA4MA==",
        ] {
            assert_eq!(one(line), Ok((anna.clone(), String::new())), "{line}");
        }
    }

    #[test]
    fn names_odd_passwords_and_other_addresses_come_through() {
        let of = |line: &str| {
            let (s, name) = one(line).unwrap();
            (s.host, s.port, s.username, s.password, name)
        };
        let is =
            |h: &str, p, u: &str, w: &str, n: &str| (h.into(), p, u.into(), w.into(), n.into());
        for (line, wanted) in [
            ("us.example.com:80:u:p US 1", is("us.example.com", 80, "u", "p", "US 1")),
            ("1.2.3.4:80:u:p # 美国 1", is("1.2.3.4", 80, "u", "p", "美国 1")),
            ("1.2.3.4:80:u:p#Tokyo 7", is("1.2.3.4", 80, "u", "p", "Tokyo 7")),
            ("u:p@1.2.3.4:80#Tokyo", is("1.2.3.4", 80, "u", "p", "Tokyo")),
            ("1.2.3.4|80|u|p#Tokyo", is("1.2.3.4", 80, "u", "p", "Tokyo")),
            ("1.2.3.4:80#Tokyo", is("1.2.3.4", 80, "", "", "Tokyo")),
            ("1.2.3.4 80 u p Tokyo", is("1.2.3.4", 80, "u", "p", "Tokyo")),
            ("1.2.3.4:80:u:a:b@c", is("1.2.3.4", 80, "u", "a:b@c", "")),
            ("1.2.3.4:80:u:a|b,c", is("1.2.3.4", 80, "u", "a|b,c", "")),
            ("u:p@ss@1.2.3.4:80", is("1.2.3.4", 80, "u", "p@ss", "")),
            ("1.2.3.4:80@u:p@ss", is("1.2.3.4", 80, "u", "p@ss", "")),
            ("[2001:DB8::1]:80:u:p", is("2001:db8::1", 80, "u", "p", "")),
            ("socks5://u%40x:p%3A1%23@1.2.3.4:80#US%201", is("1.2.3.4", 80, "u@x", "p:1#", "US 1")),
            ("1.2.3.4:80", is("1.2.3.4", 80, "", "", "")),
            ("127.0.0.1:40000 # WARP", is("127.0.0.1", 40000, "", "", "WARP")),
        ] {
            assert_eq!(of(line), wanted, "{line}");
        }
    }

    #[test]
    fn mistakes_are_named_with_their_line() {
        let list = parse(
            "\n# bought today\nnonsense\n1.2.3.4:0:u:p\nhttp://u:p@1.2.3.4:80\nss://x\n1.2.3.4:80 u\n1.2.3.4:70000:u:p\n1.2.3.4:80:u\nu@1.2.3.4:80\nsocks5://u@1.2.3.4:80#x",
        );
        let found: Vec<_> = list.iter().map(|p| (p.line, p.result.clone().unwrap_err())).collect();
        let wanted = [
            (3, FORMAT),
            (4, FORMAT),
            (5, HTTP),
            (6, OTHER_KIND),
            (7, NO_PASSWORD),
            (8, FORMAT),
            (9, NO_PASSWORD),
            (10, NO_PASSWORD),
            (11, NO_PASSWORD),
        ];
        assert_eq!(found, wanted);
        assert!(parse(" \n\n").is_empty());
    }
}
