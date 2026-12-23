//! Parse shell words and command files before any commands are executed.
//!
//! A line is a list of commands joined by `;`, newlines, `&&`, `||` or `|`. A
//! command is words plus redirections (`> file`, `>> file`, `< file`). Words
//! keep their variable references (`$NAME`, `${NAME}`, `$?`) unexpanded,
//! because an earlier command on the same line may set them: expansion happens
//! when each command runs. Expansion never splits a word, so a value with
//! spaces stays one argument.
extern crate alloc;
use alloc::{string::String, vec::Vec};

/// Part of a word: literal text, or a variable to substitute when it runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Piece {
    Text(String),
    Var(String),
}

/// One word, as pieces. A quoted empty string is a word with no text.
pub type Word = Vec<Piece>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RedirectKind {
    /// `> file`: replace the file with the output.
    Out,
    /// `>> file`: add the output to the end of the file.
    Append,
    /// `< file`: read input from the file.
    In,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Redirect {
    pub kind: RedirectKind,
    pub target: Word,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Command {
    pub words: Vec<Word>,
    pub redirects: Vec<Redirect>,
    /// Ended with `&`: started without waiting for it.
    pub background: bool,
}

/// When a command runs, given the status of the one before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Connector {
    /// First on a line, or after `;` or a newline.
    Always,
    /// After `&&`: only if the previous command succeeded.
    IfSuccess,
    /// After `||`: only if the previous command failed.
    IfFailure,
    /// A stage connected to the previous command's standard output.
    Pipe,
}

struct Parser {
    commands: Vec<(Connector, Command)>,
    connector: Connector,
    command: Command,
    word: Word,
    text: String,
    active: bool,
    redirect: Option<RedirectKind>,
}

impl Parser {
    /// Close the text run into the current word.
    fn flush_text(&mut self) {
        if !self.text.is_empty() {
            self.word.push(Piece::Text(core::mem::take(&mut self.text)));
        }
    }

    /// Close the current word, as an argument or a pending redirection target.
    fn end_word(&mut self) {
        if !self.active {
            return;
        }
        self.flush_text();
        let word = core::mem::take(&mut self.word);
        match self.redirect.take() {
            Some(kind) => self.command.redirects.push(Redirect { kind, target: word }),
            None => self.command.words.push(word),
        }
        self.active = false;
    }

    /// Close the current command, which the next one follows by `next`.
    fn end_command(&mut self, next: Connector) -> Result<(), &'static str> {
        self.end_word();
        if self.redirect.is_some() {
            return Err("a redirection needs a file name");
        }
        let command = core::mem::take(&mut self.command);
        if command.words.is_empty() {
            if !command.redirects.is_empty() {
                return Err("a redirection needs a command");
            }
            if next != Connector::Always || self.connector != Connector::Always {
                return Err("&& and || need a command on each side");
            }
        } else {
            self.commands.push((self.connector, command));
        }
        self.connector = next;
        Ok(())
    }

    fn start_redirect(&mut self, kind: RedirectKind) -> Result<(), &'static str> {
        self.end_word();
        if self.redirect.is_some() {
            return Err("a redirection needs a file name");
        }
        self.redirect = Some(kind);
        Ok(())
    }
}

/// Read a variable name after `$`, if one follows.
fn variable(chars: &mut core::iter::Peekable<core::str::Chars<'_>>) -> Result<Option<String>, &'static str> {
    match chars.peek().copied() {
        Some('?') => {
            chars.next();
            Ok(Some(String::from("?")))
        }
        Some('{') => {
            chars.next();
            let mut name = String::new();
            loop {
                match chars.next() {
                    Some('}') if !name.is_empty() => return Ok(Some(name)),
                    Some(ch) if ch == '_' || ch.is_ascii_alphanumeric() => name.push(ch),
                    _ => return Err("bad ${...} variable"),
                }
            }
        }
        Some(ch) if ch == '_' || ch.is_ascii_alphabetic() => {
            let mut name = String::new();
            while let Some(&ch) = chars.peek() {
                if ch == '_' || ch.is_ascii_alphanumeric() {
                    name.push(ch);
                    chars.next();
                } else {
                    break;
                }
            }
            Ok(Some(name))
        }
        _ => Ok(None),
    }
}

/// Quotes and escaping preserve empty arguments and literal separators.
/// Newlines and semicolons separate commands; comments start at word boundaries.
pub fn parse(input: &str) -> Result<Vec<(Connector, Command)>, &'static str> {
    let mut p = Parser {
        commands: Vec::new(),
        connector: Connector::Always,
        command: Command::default(),
        word: Word::new(),
        text: String::new(),
        active: false,
        redirect: None,
    };
    let mut quote = None;
    let mut comment = false;
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if comment {
            if ch != '\n' {
                continue;
            }
            comment = false;
        }
        if quote == Some('\'') {
            if ch == '\'' {
                quote = None
            } else {
                p.text.push(ch)
            }
            continue;
        }
        if ch == '\\' {
            let Some(next) = chars.next() else {
                return Err("unfinished escape");
            };
            if next != '\n' {
                p.text.push(if quote == Some('"') {
                    match next {
                        'n' => '\n',
                        't' => '\t',
                        other => other,
                    }
                } else {
                    next
                });
                p.active = true;
            }
            continue;
        }
        if ch == '$' {
            match variable(&mut chars)? {
                Some(name) => {
                    p.flush_text();
                    p.word.push(Piece::Var(name));
                }
                None => p.text.push('$'),
            }
            p.active = true;
            continue;
        }
        if quote == Some('"') {
            if ch == '"' {
                quote = None
            } else {
                p.text.push(ch)
            }
            continue;
        }
        match ch {
            '\'' | '"' => {
                quote = Some(ch);
                p.active = true;
            }
            '#' => {
                if !p.active {
                    comment = true
                } else {
                    p.text.push(ch)
                }
            }
            ';' | '\n' => p.end_command(Connector::Always)?,
            ch if ch.is_whitespace() => p.end_word(),
            '&' => {
                if chars.next_if_eq(&'&').is_some() {
                    p.end_command(Connector::IfSuccess)?;
                } else {
                    p.end_word();
                    if p.command.words.is_empty() || p.connector == Connector::Pipe {
                        return Err("& needs a command, and runs one program, not a pipeline");
                    }
                    p.command.background = true;
                    p.end_command(Connector::Always)?;
                }
            }
            '|' => {
                let next = if chars.next_if_eq(&'|').is_some() { Connector::IfFailure } else { Connector::Pipe };
                p.end_command(next)?;
            }
            '>' => {
                let kind = if chars.next_if_eq(&'>').is_some() { RedirectKind::Append } else { RedirectKind::Out };
                p.start_redirect(kind)?;
            }
            '<' => p.start_redirect(RedirectKind::In)?,
            _ => {
                p.text.push(ch);
                p.active = true;
            }
        }
    }
    if quote.is_some() {
        return Err("unclosed quote");
    }
    p.end_command(Connector::Always)?;
    Ok(p.commands)
}

/// The unfinished word at the end of a line being typed, for completion.
#[derive(Debug, PartialEq, Eq)]
pub struct Partial {
    /// The words before it in the same command, leading `NAME=value` ones
    /// left out. Empty when it is the command itself.
    pub before: Vec<String>,
    /// Whether it is the file of a redirection.
    pub redirect: bool,
    /// The path typed so far up to and including its last `/`, unquoted and
    /// with variables expanded.
    pub directory: String,
    /// What follows that `/`: the part to complete, unquoted.
    pub prefix: String,
    /// Where `prefix` starts in the line, quotes and escapes included.
    pub start: usize,
    /// The quote open at `start`.
    pub quote: Option<char>,
}

/// The word `line` ends in, read by the same rules as [`parse`]. `None` where
/// there is nothing to complete: in a comment, right after a closed quote or
/// an unfinished escape, or in a component with a variable, which completing
/// would replace with its value.
pub fn word_at_end(line: &[char], var: &dyn Fn(&str) -> String) -> Option<Partial> {
    let empty = |start| Partial {
        before: Vec::new(),
        redirect: false,
        directory: String::new(),
        prefix: String::new(),
        start,
        quote: None,
    };
    let mut word = empty(0);
    let mut quote = None;
    let mut active = false;
    let mut variable_in_prefix = false;
    let mut at = 0;
    while at < line.len() {
        let ch = line[at];
        at += 1;
        let literal = match (quote, ch) {
            (Some(open), ch) if ch == open => {
                quote = None;
                continue;
            }
            (Some('\''), ch) => ch,
            (_, '\\') => {
                let next = *line.get(at)?;
                at += 1;
                next
            }
            (_, '$') => {
                let braced = line.get(at) == Some(&'{');
                let from = at + braced as usize;
                let len = line[from..].iter().take_while(|c| **c == '_' || c.is_ascii_alphanumeric()).count();
                if len == 0 {
                    '$'
                } else {
                    let name: String = line[from..from + len].iter().collect();
                    at = from + len;
                    if braced && line.get(at) == Some(&'}') {
                        at += 1;
                    }
                    word.prefix.push_str(&var(&name));
                    active = true;
                    variable_in_prefix = true;
                    continue;
                }
            }
            (Some(_), ch) => ch,
            (None, '\'' | '"') => {
                quote = Some(ch);
                active = true;
                continue;
            }
            (None, '#') if !active => {
                at += line[at..].iter().position(|c| *c == '\n')?;
                continue;
            }
            (None, ch) if ch.is_whitespace() || matches!(ch, ';' | '&' | '|' | '<' | '>') => {
                let mut before = core::mem::take(&mut word.before);
                let mut redirect = word.redirect;
                if active {
                    let text = word.directory + &word.prefix;
                    let assignment = before.is_empty() && text.contains('=');
                    if !redirect && !assignment {
                        before.push(text);
                    }
                    redirect = false;
                }
                match ch {
                    '<' | '>' => redirect = true,
                    ';' | '&' | '|' | '\n' => {
                        before.clear();
                        redirect = false;
                    }
                    _ => {}
                }
                word = Partial { before, redirect, ..empty(at) };
                active = false;
                variable_in_prefix = false;
                continue;
            }
            (None, ch) => ch,
        };
        active = true;
        word.prefix.push(literal);
        if literal == '/' {
            let component = core::mem::take(&mut word.prefix);
            word.directory.push_str(&component);
            word.start = at;
            word.quote = quote;
            variable_in_prefix = false;
        }
    }
    // After `"a b"` the word is finished, whatever is in it.
    let closed = active && quote.is_none() && matches!(line.last(), Some('\'' | '"')) && {
        let escaped = line.len() >= 2 && line[line.len() - 2] == '\\';
        !escaped
    };
    (!variable_in_prefix && !closed).then_some(word)
}

/// `text` as it has to be typed inside `quote` for [`parse`] to read it back.
pub fn quoted(text: &str, quote: Option<char>) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        match quote {
            // Nothing is special in single quotes, so step out of them.
            Some('\'') if ch == '\'' => out.push_str("'\\'"),
            Some('\'') => {}
            Some(_) if matches!(ch, '"' | '\\' | '$') => out.push('\\'),
            Some(_) => {}
            None if ch.is_whitespace() || matches!(ch, '\\' | '\'' | '"' | '$' | ';' | '&' | '|' | '<' | '>' | '#') => {
                out.push('\\')
            }
            None => {}
        }
        out.push(ch);
    }
    out
}

/// A word's text with no variables substituted; for words known to be literal.
#[cfg(test)]
fn literal(word: &Word) -> String {
    word.iter()
        .map(|piece| match piece {
            Piece::Text(text) => text.clone(),
            Piece::Var(name) => alloc::format!("${{{name}}}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(input: &str) -> Vec<Vec<String>> {
        parse(input)
            .unwrap()
            .iter()
            .map(|(_, command)| command.words.iter().map(literal).collect())
            .collect()
    }

    #[test]
    fn quotes_and_empty_words() {
        assert_eq!(
            words("echo one 'two three' \"\" pre\"fix\" escaped\\ word")[0],
            ["echo", "one", "two three", "", "prefix", "escaped word"]
        );
    }

    #[test]
    fn scripts_comments_and_separators() {
        assert_eq!(
            words("# comment\necho 'a;b'; echo x#y # end\necho \"a\\nb\"\n"),
            vec![vec!["echo", "a;b"], vec!["echo", "x#y"], vec!["echo", "a\nb"]]
        );
    }

    #[test]
    fn background_commands() {
        let commands = parse("mlcde & echo x; edit a.txt &").unwrap();
        let flags: Vec<bool> = commands.iter().map(|(_, c)| c.background).collect();
        assert_eq!(flags, [true, false, true]);
        assert!(commands.iter().all(|(connector, _)| *connector == Connector::Always));
    }

    #[test]
    fn failures_are_not_partial_commands() {
        for text in [
            "echo ok; echo '",
            "echo \\",
            "echo x | | cat",
            "& echo x",
            "echo x | cat &",
            "echo x >",
            "> file",
            "&& echo y",
            "echo x &&",
            "echo x || || echo y",
            "echo ${bad name}",
        ] {
            assert!(parse(text).is_err(), "{text}");
        }
    }

    #[test]
    fn unicode_and_literal_operators() {
        assert_eq!(words("echo 'λ > α'\\\n x")[0], ["echo", "λ > α", "x"]);
        assert_eq!(words("echo a\\>b '$HOME' \"&&\"")[0], ["echo", "a>b", "$HOME", "&&"]);
    }

    #[test]
    fn connectors() {
        let commands = parse("true && echo yes || echo no; echo end").unwrap();
        let connectors: Vec<Connector> = commands.iter().map(|(c, _)| *c).collect();
        assert_eq!(
            connectors,
            [Connector::Always, Connector::IfSuccess, Connector::IfFailure, Connector::Always]
        );
    }

    #[test]
    fn pipelines() {
        let commands = parse("echo hello | grep ell | wc; false || echo fallback | cat; true && echo ok").unwrap();
        let connectors: Vec<Connector> = commands.iter().map(|(connector, _)| *connector).collect();
        assert_eq!(
            connectors,
            [
                Connector::Always,
                Connector::Pipe,
                Connector::Pipe,
                Connector::Always,
                Connector::IfFailure,
                Connector::Pipe,
                Connector::Always,
                Connector::IfSuccess,
            ]
        );
        for input in ["| cat", "echo x |", "echo x ||| cat"] {
            assert!(parse(input).is_err(), "{input}");
        }
    }

    #[test]
    fn redirections() {
        let commands = parse("echo hi >out.txt >> \"log file\" < in").unwrap();
        let command = &commands[0].1;
        assert_eq!(command.words.iter().map(literal).collect::<Vec<_>>(), ["echo", "hi"]);
        let targets: Vec<(RedirectKind, String)> =
            command.redirects.iter().map(|r| (r.kind, literal(&r.target))).collect();
        assert_eq!(
            targets,
            [
                (RedirectKind::Out, String::from("out.txt")),
                (RedirectKind::Append, String::from("log file")),
                (RedirectKind::In, String::from("in")),
            ]
        );
    }

    #[test]
    fn variables_stay_unexpanded_and_unsplit() {
        let commands = parse("echo $HOME/x \"${A}b\" $? $ 'q$HOME'").unwrap();
        assert_eq!(
            commands[0].1.words,
            vec![
                vec![Piece::Text("echo".into())],
                vec![Piece::Var("HOME".into()), Piece::Text("/x".into())],
                vec![Piece::Var("A".into()), Piece::Text("b".into())],
                vec![Piece::Var("?".into())],
                vec![Piece::Text("$".into())],
                vec![Piece::Text("q$HOME".into())],
            ]
        );
    }

    fn partial(line: &str) -> Option<Partial> {
        let line: Vec<char> = line.chars().collect();
        word_at_end(&line, &|name| String::from(if name == "HOME" { "/home" } else { "" }))
    }
    /// (words before, directory, prefix) of the word being completed.
    fn split(line: &str) -> (Vec<String>, String, String) {
        let word = partial(line).unwrap();
        (word.before, word.directory, word.prefix)
    }
    fn expected(before: &[&str], directory: &str, prefix: &str) -> (Vec<String>, String, String) {
        (before.iter().map(|w| String::from(*w)).collect(), directory.into(), prefix.into())
    }

    #[test]
    fn completion_finds_the_command() {
        for line in ["ca", "  ca", "ls; ca", "ls;ca", "ls | ca", "ls && ca", "a || ca", "X=1 ca", "ls > out; ca", "x & ca"] {
            assert_eq!(split(line), expected(&[], "", "ca"), "{line}");
        }
        assert_eq!(split("ls -l "), expected(&["ls", "-l"], "", ""));
        assert_eq!(split("./wal"), expected(&[], "./", "wal"));
    }
    #[test]
    fn completion_splits_paths() {
        assert_eq!(split("cat /home/ex"), expected(&["cat"], "/home/", "ex"));
        assert_eq!(split("cat ../../sys"), expected(&["cat"], "../../", "sys"));
        assert_eq!(split("cd .."), expected(&["cd"], "", ".."));
        assert_eq!(split("cat $HOME/ex"), expected(&["cat"], "/home/", "ex"));
        assert_eq!(split("cat ${HOME}/ex"), expected(&["cat"], "/home/", "ex"));
        assert_eq!(partial("cat /home/ex").unwrap().start, 10);
        let word = partial("ls > /tmp/o").unwrap();
        assert!(word.redirect && word.directory == "/tmp/" && word.prefix == "o");
        assert!(!partial("ls > /tmp/o ").unwrap().redirect);
    }
    #[test]
    fn completion_understands_quotes() {
        assert_eq!(split("cat my\\ fi"), expected(&["cat"], "", "my fi"));
        assert_eq!(split("cat \"my dir/fi"), expected(&["cat"], "my dir/", "fi"));
        assert_eq!(partial("cat \"my dir/fi").unwrap().quote, Some('"'));
        // The quote is inside the component, so it is replaced along with it.
        let word = partial("cat a/\"b c").unwrap();
        assert_eq!((word.start, word.quote), (6, None));
        assert_eq!(split("grep 'a;b' fi"), expected(&["grep", "a;b"], "", "fi"));
    }
    #[test]
    fn completion_stays_out_of_the_way() {
        for line in ["ls # com", "cat \"done\"", "cat a\\", "echo $HO", "echo x$HOME"] {
            assert_eq!(partial(line), None, "{line}");
        }
    }
    #[test]
    fn completed_names_read_back() {
        for name in ["plain", "two words", "it's", "a\"b", "$cash\\", "a;b&c|d<e>f", "#1"] {
            for quote in [None, Some('"'), Some('\'')] {
                let mut line = String::from("cat ");
                line.extend(quote);
                line.push_str(&quoted(name, quote));
                line.extend(quote);
                assert_eq!(words(&line), [["cat", name]], "{line}");
            }
        }
    }
}
