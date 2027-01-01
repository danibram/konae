pub fn quote_identifier(value: &str) -> String {
    format!("\"{}\"", value.replace('"', "\"\""))
}

pub(crate) fn lower_sql_identifier(value: &str, max_bytes: usize) -> bool {
    let mut bytes = value.bytes();
    matches!(bytes.next(), Some(b'a'..=b'z'))
        && value.len() <= max_bytes
        && bytes.all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'_'))
}

pub(crate) fn matches_search_predicate(statement: &str, position: usize) -> bool {
    let tokens = sql_tokens(statement);
    let binding = position.to_string();
    let expected = ["id", "in", "(", "select", "value", "from", "json_each", "(", "?", &binding, ")", ")"];
    let mut matches = 0;
    for (index, token) in tokens.iter().enumerate() {
        if token.kind != SqlTokKind::Symbol {
            continue;
        }
        let next = tokens.get(index + 1);
        if [":", "@", "$"].contains(&token.text.as_str()) && next.is_some_and(|next| next.kind == SqlTokKind::Word) {
            return false;
        }
        if !token.is_symbol("?") {
            continue;
        }
        let Some(number) = next.filter(|number| {
            number.kind == SqlTokKind::Symbol
                && number.start == token.start + 1
                && number.text.bytes().next().is_some_and(|byte| matches!(byte, b'1'..=b'9'))
                && number.text.bytes().all(|byte| byte.is_ascii_digit())
        }) else {
            return false;
        };
        if number.text != binding {
            continue;
        }
        let Some(predicate) = index.checked_sub(8).and_then(|start| tokens.get(start..start + expected.len())) else {
            return false;
        };
        if !predicate
            .iter()
            .zip(expected)
            .all(|(actual, part)| actual.kind != SqlTokKind::String && actual.text.eq_ignore_ascii_case(part))
        {
            return false;
        }
        matches += 1;
    }
    matches == 1
}

pub fn unbounded_query_reason(sql: &str) -> Option<&'static str> {
    let tokens = sql_tokens(sql);
    query_reason(&tokens)
}

fn query_reason(tokens: &[SqlTok]) -> Option<&'static str> {
    let top: Vec<&SqlTok> = tokens.iter().filter(|token| token.depth == 0).collect();
    if limit_index(&top).is_some() {
        return None;
    }
    if top.iter().any(|token| token.is_any(&["EXCEPT", "INTERSECT", "UNION"])) {
        return Some("combines more than one query and has no LIMIT on the whole result.");
    }
    if tokens.iter().any(|token| token.is_word("OVER")) {
        return Some("uses OVER, which keeps one result row per stored row, and has no LIMIT.");
    }
    let Some(from) = top.iter().position(|token| token.is_word("FROM")) else {
        return None;
    };
    for pair in top.windows(2) {
        if pair[0].is_word("GROUP") && pair[1].is_word("BY") {
            return Some("groups rows and has no LIMIT, so the result can grow with the data.");
        }
    }
    let Some(select) = top.iter().position(|token| token.is_word("SELECT")) else {
        return Some("reads rows and has no LIMIT.");
    };
    if select >= from
        || !aggregate_select_list(
            &tokens
                .iter()
                .filter(|token| token.start > top[select].start && token.start < top[from].start)
                .collect::<Vec<_>>(),
        )
    {
        return Some("reads rows and has no LIMIT.");
    }
    None
}

pub fn limit_index(top: &[&SqlTok]) -> Option<usize> {
    top.iter().enumerate().position(|(index, token)| {
        let parameter = index > 0 && [":", "@", "$"].iter().any(|symbol| top[index - 1].is_symbol(symbol));
        token.is_word("LIMIT") && !parameter
    })
}

fn agent_select(sql: &str) -> Option<&str> {
    let source = sql.trim();
    let statement = source.strip_suffix(';').unwrap_or(source).trim();
    let select = statement.as_bytes().get(..6).is_some_and(|start| start.eq_ignore_ascii_case(b"select"));
    (select && statement[6..].starts_with(char::is_whitespace) && !statement.contains(';')).then_some(statement)
}

pub fn agent_sql_is_read_only(sql: &str) -> bool {
    agent_select(sql).is_some()
}

pub fn agent_sql_is_bounded_read(sql: &str) -> bool {
    agent_select(sql).is_some_and(agent_sql_has_bounded_limit)
}

pub fn agent_sql_has_bounded_limit(statement: &str) -> bool {
    let tokens = sql_tokens(statement);
    let top: Vec<&SqlTok> = tokens.iter().filter(|token| token.depth == 0).collect();
    let Some(index) = limit_index(&top) else {
        return false;
    };
    let integer =
        |token: &SqlTok| token.kind == SqlTokKind::Symbol && token.text.bytes().all(|byte| byte.is_ascii_digit());
    let limit = match &top[index + 1..] {
        [limit] => limit,
        [limit, offset, rows] if offset.is_word("OFFSET") && integer(rows) => limit,
        _ => return false,
    };
    integer(limit) && limit.text.parse::<u32>().is_ok_and(|rows| (1..=1000).contains(&rows))
}

pub fn aggregate_select_list(mut list: &[&SqlTok]) -> bool {
    if list.first().is_some_and(|token| token.is_any(&["ALL", "DISTINCT"])) {
        list = &list[1..];
    }
    !list.is_empty()
        && split_expressions(list, 0).all(|mut expression| {
            if let Some(alias) = expression.iter().position(|token| token.depth == 0 && token.is_word("AS")) {
                expression = &expression[..alias];
            } else if expression.last().is_some_and(|token| matches!(token.kind, SqlTokKind::Word | SqlTokKind::Ident))
                && expression.len() > 1
                && expression[expression.len() - 2].is_symbol(")")
            {
                expression = &expression[..expression.len() - 1];
            }
            total_expression(expression)
        })
}

fn split_expressions<T: std::borrow::Borrow<SqlTok>>(list: &[T], depth: i32) -> impl Iterator<Item = &[T]> {
    list.split(move |token| {
        let token = token.borrow();
        token.depth == depth && token.is_symbol(",")
    })
}

fn total_expression(list: &[&SqlTok]) -> bool {
    if list.len() < 3 {
        return false;
    }
    let name = list[0];
    if name.kind != SqlTokKind::Word
        || !list[1].is_symbol("(")
        || !list[list.len() - 1].is_symbol(")")
        || list[list.len() - 1].depth != name.depth
    {
        return false;
    }
    if list.iter().enumerate().position(|(index, token)| index > 1 && token.is_symbol(")") && token.depth == name.depth)
        != Some(list.len() - 1)
    {
        return false;
    }
    let args: Vec<_> = split_expressions(&list[2..list.len() - 1], name.depth + 1).collect();
    if name.is_any(&["AVG", "COUNT", "GROUP_CONCAT", "MAX", "MIN", "SUM", "TOTAL"]) {
        return args.iter().all(|arg| !arg.is_empty())
            && (args.len() == 1 || name.is_word("GROUP_CONCAT") && args.len() == 2);
    }
    if !name.is_any(&["COALESCE", "IFNULL"]) || args.len() < 2 || name.is_word("IFNULL") && args.len() != 2 {
        return false;
    }
    args.iter().any(|arg| total_expression(arg))
        && args.iter().all(|arg| total_expression(arg) || constant_expression(arg))
}

fn constant_expression(mut list: &[&SqlTok]) -> bool {
    if list.len() == 2 && (list[0].is_symbol("+") || list[0].is_symbol("-")) {
        list = &list[1..];
    }
    if list.len() != 1 {
        return false;
    }
    let token = list[0];
    token.kind == SqlTokKind::String
        || token.is_word("NULL")
        || token.kind == SqlTokKind::Symbol && {
            let parts = token.text.split('.').collect::<Vec<_>>();
            parts.len() <= 2 && parts.iter().all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        }
}

#[derive(Clone, Copy, PartialEq)]
#[repr(u32)]
pub enum SqlTokKind {
    Word = 0,
    Ident = 1,
    String = 2,
    Symbol = 3,
}

pub struct SqlTok {
    pub kind: SqlTokKind,
    pub text: String,
    pub depth: i32,
    pub start: usize,
    #[cfg(target_arch = "wasm32")]
    pub end: usize,
    #[cfg(target_arch = "wasm32")]
    pub body_end: usize,
}

impl SqlTok {
    fn new(kind: SqlTokKind, text: String, depth: i32, span: std::ops::Range<usize>, _body_end: usize) -> Self {
        Self {
            kind,
            text,
            depth,
            start: span.start,
            #[cfg(target_arch = "wasm32")]
            end: span.end,
            #[cfg(target_arch = "wasm32")]
            body_end: _body_end,
        }
    }

    pub fn is_word(&self, word: &str) -> bool {
        self.kind == SqlTokKind::Word
            && if cfg!(target_arch = "wasm32") && !self.text.is_ascii() {
                self.text.to_uppercase() == word
            } else {
                self.text.eq_ignore_ascii_case(word)
            }
    }

    pub fn is_any(&self, words: &[&str]) -> bool {
        words.iter().any(|word| self.is_word(word))
    }

    pub fn is_symbol(&self, text: &str) -> bool {
        self.kind == SqlTokKind::Symbol && self.text == text
    }
}

pub fn sql_tokens(sql: &str) -> Vec<SqlTok> {
    let chars: Vec<char> = sql.chars().collect();
    scan_tokens(WordRules::Action, chars.len(), |index| chars[index], SqlTok::new)
}

pub(crate) fn referenced_names(tokens: &[SqlTok]) -> impl Iterator<Item = &SqlTok> {
    let mut from = Vec::new();
    tokens.iter().enumerate().filter_map(move |(at, token)| {
        let depth = token.depth as usize;
        if token.is_any(&["FROM", "JOIN"]) {
            if from.len() <= depth {
                from.resize(depth + 1, false);
            }
            from[depth] = true;
        } else if token.is_any(&[
            "SELECT",
            "WHERE",
            "GROUP",
            "HAVING",
            "ORDER",
            "LIMIT",
            "RETURNING",
            "UNION",
            "INTERSECT",
            "EXCEPT",
        ]) && let Some(active) = from.get_mut(depth)
        {
            *active = false;
        }
        let previous = at.checked_sub(1).and_then(|index| tokens.get(index));
        let relation = previous.is_some_and(|previous| {
            previous.is_any(&["FROM", "JOIN", "UPDATE", "INTO", "TABLE"])
                || previous.is_symbol(".")
                || previous.is_symbol(",") && from.get(depth) == Some(&true)
                || previous.is_any(&["ROLLBACK", "ABORT", "FAIL", "IGNORE", "REPLACE"])
                    && at.checked_sub(2).and_then(|index| tokens.get(index)).is_some_and(|token| token.is_word("OR"))
        });
        (matches!(token.kind, SqlTokKind::Ident | SqlTokKind::Word) || token.kind == SqlTokKind::String && relation)
            .then_some(token)
    })
}

fn is_schema_word(char: char) -> bool {
    char.is_alphanumeric() || matches!(char, '_' | '$')
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum WordRules {
    Action,
    Schema,
}

pub(crate) fn scan_tokens<T>(
    rules: WordRules,
    length: usize,
    char_at: impl Fn(usize) -> char,
    emit: impl Fn(SqlTokKind, String, i32, std::ops::Range<usize>, usize) -> T,
) -> Vec<T> {
    let schema = rules == WordRules::Schema;
    let at = |index| (index < length).then(|| char_at(index));
    let mut tokens = Vec::new();
    let mut depth = 0i32;
    let mut index = 0;
    while index < length {
        let char = char_at(index);
        let next = at(index + 1);
        if schema && char.is_whitespace() {
            index += 1;
            continue;
        }
        if char == '-' && next == Some('-') {
            index += 2;
            while index < length && char_at(index) != '\n' {
                index += 1;
            }
            if index < length {
                index += 1;
            }
            continue;
        }
        if char == '/' && next == Some('*') {
            index += 2;
            while index + 1 < length && !(char_at(index) == '*' && char_at(index + 1) == '/') {
                index += 1;
            }
            index = (index + 2).min(length);
            continue;
        }
        if char == '\'' || char == '"' || char == '`' || char == '[' {
            let close = if char == '[' { ']' } else { char };
            let mut end = index + 1;
            let mut text = String::new();
            while end < length {
                if char_at(end) == close {
                    if close != ']' && at(end + 1) == Some(close) {
                        text.push(close);
                        end += 2;
                        continue;
                    }
                    break;
                }
                text.push(char_at(end));
                end += 1;
            }
            let span_end = (end + 1).min(length);
            let kind = if char == '\'' { SqlTokKind::String } else { SqlTokKind::Ident };
            tokens.push(emit(kind, text, depth, index..span_end, end));
            index = span_end;
            continue;
        }
        let word = if schema { is_schema_word(char) } else { is_sql_word_start(char) };
        if word || char.is_ascii_digit() {
            let continues = |char: char| {
                if schema {
                    is_schema_word(char) || char == '.'
                } else if word {
                    is_sql_word_cont(char)
                } else {
                    char.is_ascii_alphanumeric() || matches!(char, '.' | '_')
                }
            };
            let mut end = index + 1;
            while end < length && continues(char_at(end)) {
                end += 1;
            }
            let kind = if word { SqlTokKind::Word } else { SqlTokKind::Symbol };
            tokens.push(emit(kind, (index..end).map(&char_at).collect(), depth, index..end, end));
            index = end;
            continue;
        }
        if char.is_whitespace() {
            index += 1;
            continue;
        }
        if char == ')' {
            depth = (depth - 1).max(0);
        }
        tokens.push(emit(SqlTokKind::Symbol, char.to_string(), depth, index..index + 1, index + 1));
        if char == '(' {
            depth += 1;
        }
        index += 1;
    }
    tokens
}

pub fn is_sql_word_start(char: char) -> bool {
    char.is_ascii_alphabetic() || char == '_' || (char as u32) >= 0x80
}

pub fn is_sql_word_cont(char: char) -> bool {
    char.is_ascii_alphanumeric() || char == '_' || char == '$' || (char as u32) >= 0x80
}

pub fn page_column_tokens(tokens: &[SqlTok]) -> Option<impl Iterator<Item = &SqlTok>> {
    let select = tokens.iter().position(|token| token.depth == 0 && token.is_word("SELECT"))?;
    let projection = &tokens[select + 1..];
    let end = projection
        .iter()
        .position(|token| token.depth == 0 && token.is_any(&["FROM", "WHERE", "GROUP", "ORDER", "LIMIT", "UNION"]))
        .unwrap_or(projection.len());
    let projection = &projection[..end];
    if projection.len() == 1 && projection[0].depth == 0 && projection[0].is_symbol("*") {
        return None;
    }
    Some(split_expressions(projection, 0).filter_map(|expression| {
        let alias = expression.iter().rposition(|token| token.depth == 0 && token.is_word("AS"));
        // The editor treats a trailing AS without an alias as unnamed.
        let selected = match alias {
            Some(index) if cfg!(target_arch = "wasm32") => expression.get(index + 1),
            _ => alias.and_then(|index| expression.get(index + 1)).or_else(|| expression.last()),
        };
        selected.filter(|token| matches!(token.kind, SqlTokKind::Word | SqlTokKind::Ident))
    }))
}
