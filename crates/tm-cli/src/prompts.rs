//! Terminal prompts in the style of `@clack/prompts`, which upstream's
//! setup and settings flows use: intro/outro, select, multiselect, text,
//! password, confirm, spinner, note and log lines.
//!
//! Every flow talks to the [`Ui`] trait; [`Clack`] draws on the terminal
//! with crossterm, [`Scripted`] replays answers in tests. `None` from a
//! prompt is clack's cancel symbol (Esc or Ctrl+C).

use std::io::Write;

use crossterm::cursor::MoveToColumn;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::style::Stylize;
use crossterm::terminal::{self, Clear, ClearType};
use crossterm::{QueueableCommand, cursor};

/// One option of a select / multiselect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub value: String,
    pub label: String,
    pub hint: Option<String>,
}

impl Choice {
    pub fn new(value: &str, label: &str) -> Self {
        Choice { value: value.into(), label: label.into(), hint: None }
    }

    pub fn hint(mut self, hint: &str) -> Self {
        self.hint = Some(hint.into());
        self
    }
}

pub type Validate<'a> = &'a dyn Fn(&str) -> Option<String>;

/// The prompt surface the flows use.
pub trait Ui {
    fn intro(&mut self, title: &str);
    fn outro(&mut self, message: &str);
    fn cancel(&mut self, message: &str);
    fn info(&mut self, message: &str);
    fn warn(&mut self, message: &str);
    fn note(&mut self, body: &str, title: &str);
    fn select(
        &mut self,
        message: &str,
        options: &[Choice],
        initial: Option<&str>,
        max_items: Option<usize>,
    ) -> Option<String>;
    fn multiselect(
        &mut self,
        message: &str,
        options: &[Choice],
        initial: &[String],
        required: bool,
        max_items: Option<usize>,
    ) -> Option<Vec<String>>;
    /// Returns the typed value, or `default` when submitted empty.
    fn text(&mut self, message: &str, placeholder: &str, default: &str, validate: Validate<'_>) -> Option<String>;
    fn password(&mut self, message: &str, validate: Validate<'_>) -> Option<String>;
    fn confirm(&mut self, message: &str, initial: bool) -> Option<bool>;
    fn spinner_start(&mut self, message: &str);
    /// `code` 0 = success, otherwise an error line.
    fn spinner_stop(&mut self, message: &str, code: i32);
}

// ------------------------------------------------------------------ Clack

const BAR: &str = "│";

/// The terminal implementation.
#[derive(Default)]
pub struct Clack {
    spinner: Option<std::time::Instant>,
}

impl Clack {
    pub fn new() -> Self {
        Self::default()
    }
}

fn gray(s: &str) -> String {
    s.dark_grey().to_string()
}

fn println_raw(line: &str) {
    let mut out = std::io::stdout();
    let _ = write!(out, "{line}\r\n");
    let _ = out.flush();
}

/// A live block of lines that is redrawn in place.
struct Block {
    lines: usize,
}

impl Block {
    fn draw(&mut self, lines: &[String]) {
        let mut out = std::io::stdout();
        if self.lines > 0 {
            let _ = out.queue(cursor::MoveUp(self.lines as u16));
        }
        let _ = out.queue(MoveToColumn(0));
        let _ = out.queue(Clear(ClearType::FromCursorDown));
        for line in lines {
            let _ = write!(out, "{line}\r\n");
        }
        let _ = out.flush();
        self.lines = lines.len();
    }
}

struct Raw;

impl Raw {
    fn enter() -> Raw {
        let _ = terminal::enable_raw_mode();
        let _ = std::io::stdout().queue(cursor::Hide).map(|o| o.flush());
        Raw
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        let _ = std::io::stdout().queue(cursor::Show).map(|o| o.flush());
        let _ = terminal::disable_raw_mode();
    }
}

enum Key {
    Up,
    Down,
    Left,
    Right,
    Enter,
    Space,
    Cancel,
    Backspace,
    Char(char),
    Other,
}

fn read_key() -> Key {
    loop {
        let Ok(Event::Key(KeyEvent { code, modifiers, kind, .. })) = event::read() else { continue };
        if kind == KeyEventKind::Release {
            continue;
        }
        return match code {
            KeyCode::Char('c') if modifiers.contains(KeyModifiers::CONTROL) => Key::Cancel,
            KeyCode::Esc => Key::Cancel,
            KeyCode::Up => Key::Up,
            KeyCode::Down => Key::Down,
            KeyCode::Left => Key::Left,
            KeyCode::Right => Key::Right,
            KeyCode::Enter => Key::Enter,
            KeyCode::Backspace => Key::Backspace,
            KeyCode::Char(' ') => Key::Space,
            KeyCode::Char(c) => Key::Char(c),
            _ => Key::Other,
        };
    }
}

fn header(state: char, message: &str) -> String {
    let symbol = match state {
        'a' => "◆".cyan().to_string(),
        's' => "◇".green().to_string(),
        'c' => "■".red().to_string(),
        _ => "▲".yellow().to_string(),
    };
    format!("{}\r\n{symbol}  {message}", gray(BAR))
}

fn window<T>(items: &[T], cursor: usize, max: usize) -> (usize, usize) {
    if items.len() <= max {
        return (0, items.len());
    }
    let start = cursor.saturating_sub(max / 2).min(items.len() - max);
    (start, start + max)
}

impl Ui for Clack {
    fn intro(&mut self, title: &str) {
        println_raw(&format!("{}  {title}", gray("┌")));
    }

    fn outro(&mut self, message: &str) {
        println_raw(&gray(BAR));
        println_raw(&format!("{}  {message}", gray("└")));
        println_raw("");
    }

    fn cancel(&mut self, message: &str) {
        println_raw(&format!("{}  {}", gray("└"), message.red()));
        println_raw("");
    }

    fn info(&mut self, message: &str) {
        println_raw(&gray(BAR));
        for (i, line) in message.lines().enumerate() {
            let lead = if i == 0 { "●".blue().to_string() } else { gray(BAR) };
            println_raw(&format!("{lead}  {line}"));
        }
    }

    fn warn(&mut self, message: &str) {
        println_raw(&gray(BAR));
        for (i, line) in message.lines().enumerate() {
            let lead = if i == 0 { "▲".yellow().to_string() } else { gray(BAR) };
            println_raw(&format!("{lead}  {line}"));
        }
    }

    fn note(&mut self, body: &str, title: &str) {
        let width = body
            .lines()
            .map(unicode_width::UnicodeWidthStr::width)
            .chain([unicode_width::UnicodeWidthStr::width(title)])
            .max()
            .unwrap_or(0)
            + 2;
        let title_width = unicode_width::UnicodeWidthStr::width(title);
        println_raw(&gray(BAR));
        println_raw(&format!(
            "{}  {title} {}",
            "◇".green(),
            gray(&format!("{}╮", "─".repeat(width.saturating_sub(title_width + 1))))
        ));
        println_raw(&format!("{}{}{}", gray(BAR), " ".repeat(width + 2), gray(BAR)));
        for line in body.lines() {
            let pad = width - unicode_width::UnicodeWidthStr::width(line);
            println_raw(&format!("{}  {}{}{}", gray(BAR), gray(line), " ".repeat(pad), gray(BAR)));
        }
        println_raw(&format!("{}{}{}", gray(BAR), " ".repeat(width + 2), gray(BAR)));
        println_raw(&gray(&format!("├{}╯", "─".repeat(width + 2))));
    }

    fn select(
        &mut self,
        message: &str,
        options: &[Choice],
        initial: Option<&str>,
        max_items: Option<usize>,
    ) -> Option<String> {
        let _raw = Raw::enter();
        let mut cursor = initial.and_then(|v| options.iter().position(|o| o.value == v)).unwrap_or(0);
        let max = max_items.unwrap_or(usize::MAX).max(5);
        let mut block = Block { lines: 0 };
        loop {
            let mut lines = vec![header('a', message)];
            let (start, end) = window(options, cursor, max);
            for (i, option) in options.iter().enumerate().take(end).skip(start) {
                let line = if i == cursor {
                    let hint = option.hint.as_ref().map(|h| gray(&format!(" ({h})"))).unwrap_or_default();
                    format!("{}  {} {}{hint}", BAR.cyan(), "●".green(), option.label)
                } else {
                    format!("{}  {} {}", BAR.cyan(), gray("○"), gray(&option.label))
                };
                lines.push(line);
            }
            lines.push("└".cyan().to_string());
            block.draw(&lines.join("\r\n").split("\r\n").map(String::from).collect::<Vec<_>>());
            match read_key() {
                Key::Up | Key::Left => cursor = (cursor + options.len() - 1) % options.len(),
                Key::Down | Key::Right => cursor = (cursor + 1) % options.len(),
                Key::Enter => {
                    let label = options[cursor].label.clone();
                    block.draw(&[
                        gray(BAR),
                        format!("{}  {message}", "◇".green()),
                        format!("{}  {}", gray(BAR), gray(&label)),
                    ]);
                    return Some(options[cursor].value.clone());
                }
                Key::Cancel => {
                    block.draw(&[
                        gray(BAR),
                        format!("{}  {message}", "■".red()),
                        format!("{}  {}", gray(BAR), gray(&options[cursor].label).crossed_out()),
                    ]);
                    return None;
                }
                _ => {}
            }
        }
    }

    fn multiselect(
        &mut self,
        message: &str,
        options: &[Choice],
        initial: &[String],
        required: bool,
        max_items: Option<usize>,
    ) -> Option<Vec<String>> {
        let _raw = Raw::enter();
        let mut cursor = 0;
        let mut selected: Vec<String> = initial.to_vec();
        let max = max_items.unwrap_or(usize::MAX).max(5);
        let mut block = Block { lines: 0 };
        let mut error: Option<String> = None;
        loop {
            let tone = if error.is_some() { 'e' } else { 'a' };
            let mut lines: Vec<String> = header(tone, message).split("\r\n").map(String::from).collect();
            let (start, end) = window(options, cursor, max);
            for (i, option) in options.iter().enumerate().take(end).skip(start) {
                let on = selected.contains(&option.value);
                let mark = if on { "◼".green().to_string() } else { gray("◻") };
                let label = if i == cursor { option.label.clone() } else { gray(&option.label) };
                let hint = if i == cursor {
                    option.hint.as_ref().map(|h| gray(&format!(" ({h})"))).unwrap_or_default()
                } else {
                    String::new()
                };
                lines.push(format!("{}  {mark} {label}{hint}", BAR.cyan()));
            }
            match &error {
                Some(e) => lines.push(format!("{}  {}", "└".yellow(), e.as_str().yellow())),
                None => lines.push("└".cyan().to_string()),
            }
            block.draw(&lines);
            match read_key() {
                Key::Up | Key::Left => cursor = (cursor + options.len() - 1) % options.len(),
                Key::Down | Key::Right => cursor = (cursor + 1) % options.len(),
                Key::Space => {
                    error = None;
                    let value = &options[cursor].value;
                    if let Some(i) = selected.iter().position(|v| v == value) {
                        selected.remove(i);
                    } else {
                        selected.push(value.clone());
                    }
                }
                Key::Char('a') => {
                    error = None;
                    selected = if selected.len() == options.len() {
                        Vec::new()
                    } else {
                        options.iter().map(|o| o.value.clone()).collect()
                    };
                }
                Key::Enter => {
                    if required && selected.is_empty() {
                        error =
                            Some("Please select at least one option. Press space to select, enter to submit".into());
                        continue;
                    }
                    // Keep the option order (clack returns values in option order).
                    let ordered: Vec<String> =
                        options.iter().filter(|o| selected.contains(&o.value)).map(|o| o.value.clone()).collect();
                    let labels: Vec<&str> =
                        options.iter().filter(|o| selected.contains(&o.value)).map(|o| o.label.as_str()).collect();
                    block.draw(&[
                        gray(BAR),
                        format!("{}  {message}", "◇".green()),
                        format!("{}  {}", gray(BAR), gray(&labels.join(", "))),
                    ]);
                    return Some(ordered);
                }
                Key::Cancel => {
                    block.draw(&[gray(BAR), format!("{}  {message}", "■".red()), gray(BAR)]);
                    return None;
                }
                _ => {}
            }
        }
    }

    fn text(&mut self, message: &str, placeholder: &str, default: &str, validate: Validate<'_>) -> Option<String> {
        read_line(message, placeholder, default, validate, false)
    }

    fn password(&mut self, message: &str, validate: Validate<'_>) -> Option<String> {
        read_line(message, "", "", validate, true)
    }

    fn confirm(&mut self, message: &str, initial: bool) -> Option<bool> {
        let _raw = Raw::enter();
        let mut value = initial;
        let mut block = Block { lines: 0 };
        loop {
            let yes = if value { format!("{} Yes", "●".green()) } else { gray("○ Yes") };
            let no = if !value { format!("{} No", "●".green()) } else { gray("○ No") };
            let mut lines: Vec<String> = header('a', message).split("\r\n").map(String::from).collect();
            lines.push(format!("{}  {yes} {} {no}", BAR.cyan(), gray("/")));
            lines.push("└".cyan().to_string());
            block.draw(&lines);
            match read_key() {
                Key::Left | Key::Right | Key::Up | Key::Down => value = !value,
                Key::Char('y') | Key::Char('Y') => value = true,
                Key::Char('n') | Key::Char('N') => value = false,
                Key::Enter => {
                    block.draw(&[
                        gray(BAR),
                        format!("{}  {message}", "◇".green()),
                        format!("{}  {}", gray(BAR), gray(if value { "Yes" } else { "No" })),
                    ]);
                    return Some(value);
                }
                Key::Cancel => {
                    block.draw(&[gray(BAR), format!("{}  {message}", "■".red()), gray(BAR)]);
                    return None;
                }
                _ => {}
            }
        }
    }

    fn spinner_start(&mut self, message: &str) {
        self.spinner = Some(std::time::Instant::now());
        println_raw(&gray(BAR));
        let mut out = std::io::stdout();
        let _ = write!(out, "{}  {message}...", "◒".magenta());
        let _ = out.flush();
    }

    fn spinner_stop(&mut self, message: &str, code: i32) {
        self.spinner = None;
        let mut out = std::io::stdout();
        let _ = out.queue(MoveToColumn(0));
        let _ = out.queue(Clear(ClearType::CurrentLine));
        let symbol = if code == 0 { "◇".green().to_string() } else { "■".red().to_string() };
        let _ = write!(out, "{symbol}  {message}\r\n");
        let _ = out.flush();
    }
}

fn read_line(message: &str, placeholder: &str, default: &str, validate: Validate<'_>, masked: bool) -> Option<String> {
    let _raw = Raw::enter();
    let mut value = String::new();
    let mut error: Option<String> = None;
    let mut block = Block { lines: 0 };
    loop {
        let tone = if error.is_some() { 'e' } else { 'a' };
        let bar = if error.is_some() { BAR.yellow().to_string() } else { BAR.cyan().to_string() };
        let shown = if masked {
            "▪".repeat(value.chars().count())
        } else if value.is_empty() && !placeholder.is_empty() {
            gray(placeholder)
        } else {
            value.clone()
        };
        let mut lines: Vec<String> = header(tone, message).split("\r\n").map(String::from).collect();
        lines.push(format!("{bar}  {shown}{}", "█".dark_grey()));
        match &error {
            Some(e) => lines.push(format!("{}  {}", "└".yellow(), e.as_str().yellow())),
            None => lines.push("└".cyan().to_string()),
        }
        block.draw(&lines);
        match read_key() {
            Key::Char(c) => {
                value.push(c);
                error = None;
            }
            Key::Space => {
                value.push(' ');
                error = None;
            }
            Key::Backspace => {
                value.pop();
                error = None;
            }
            Key::Enter => {
                if let Some(e) = validate(&value) {
                    error = Some(e);
                    continue;
                }
                let result = if value.is_empty() { default.to_string() } else { value.clone() };
                let echo = if masked { "▪".repeat(value.chars().count()) } else { result.clone() };
                block.draw(&[
                    gray(BAR),
                    format!("{}  {message}", "◇".green()),
                    format!("{}  {}", gray(BAR), gray(&echo)),
                ]);
                return Some(result);
            }
            Key::Cancel => {
                block.draw(&[gray(BAR), format!("{}  {message}", "■".red()), gray(BAR)]);
                return None;
            }
            _ => {}
        }
    }
}

// --------------------------------------------------------------- Scripted

/// A scripted answer for [`Scripted`].
#[derive(Debug, Clone, PartialEq)]
pub enum Answer {
    Select(String),
    Multi(Vec<String>),
    Text(String),
    Confirm(bool),
    Cancel,
}

/// Replays answers in order and records the transcript (tests).
#[derive(Debug, Default)]
pub struct Scripted {
    pub answers: std::collections::VecDeque<Answer>,
    pub transcript: Vec<String>,
}

impl Scripted {
    pub fn new(answers: Vec<Answer>) -> Self {
        Scripted { answers: answers.into(), transcript: Vec::new() }
    }

    fn next(&mut self, prompt: &str) -> Answer {
        self.answers.pop_front().unwrap_or_else(|| panic!("no scripted answer for {prompt}"))
    }
}

impl Ui for Scripted {
    fn intro(&mut self, title: &str) {
        self.transcript.push(format!("intro {title}"));
    }
    fn outro(&mut self, message: &str) {
        self.transcript.push(format!("outro {message}"));
    }
    fn cancel(&mut self, message: &str) {
        self.transcript.push(format!("cancel {message}"));
    }
    fn info(&mut self, message: &str) {
        self.transcript.push(format!("info {message}"));
    }
    fn warn(&mut self, message: &str) {
        self.transcript.push(format!("warn {message}"));
    }
    fn note(&mut self, body: &str, title: &str) {
        self.transcript.push(format!("note {title}: {body}"));
    }
    fn select(&mut self, message: &str, options: &[Choice], initial: Option<&str>, _: Option<usize>) -> Option<String> {
        let labels: Vec<&str> = options.iter().map(|o| o.label.as_str()).collect();
        self.transcript.push(format!("select {message} [{}] initial={}", labels.join("|"), initial.unwrap_or("")));
        match self.next(message) {
            Answer::Select(v) => {
                assert!(options.iter().any(|o| o.value == v), "{v} is not an option of {message}");
                Some(v)
            }
            Answer::Cancel => None,
            other => panic!("unexpected answer {other:?} for select {message}"),
        }
    }
    fn multiselect(
        &mut self,
        message: &str,
        _: &[Choice],
        initial: &[String],
        _: bool,
        _: Option<usize>,
    ) -> Option<Vec<String>> {
        self.transcript.push(format!("multiselect {message} initial={}", initial.join(",")));
        match self.next(message) {
            Answer::Multi(v) => Some(v),
            Answer::Cancel => None,
            other => panic!("unexpected answer {other:?} for multiselect {message}"),
        }
    }
    fn text(&mut self, message: &str, _: &str, default: &str, validate: Validate<'_>) -> Option<String> {
        self.transcript.push(format!("text {message} default={default}"));
        match self.next(message) {
            Answer::Text(v) => {
                if let Some(e) = validate(&v) {
                    panic!("validation failed for {message}: {e}");
                }
                Some(if v.is_empty() { default.to_string() } else { v })
            }
            Answer::Cancel => None,
            other => panic!("unexpected answer {other:?} for text {message}"),
        }
    }
    fn password(&mut self, message: &str, validate: Validate<'_>) -> Option<String> {
        self.transcript.push(format!("password {message}"));
        match self.next(message) {
            Answer::Text(v) => {
                if let Some(e) = validate(&v) {
                    panic!("validation failed for {message}: {e}");
                }
                Some(v)
            }
            Answer::Cancel => None,
            other => panic!("unexpected answer {other:?} for password {message}"),
        }
    }
    fn confirm(&mut self, message: &str, initial: bool) -> Option<bool> {
        self.transcript.push(format!("confirm {message} initial={initial}"));
        match self.next(message) {
            Answer::Confirm(v) => Some(v),
            Answer::Cancel => None,
            other => panic!("unexpected answer {other:?} for confirm {message}"),
        }
    }
    fn spinner_start(&mut self, message: &str) {
        self.transcript.push(format!("spinner {message}"));
    }
    fn spinner_stop(&mut self, message: &str, code: i32) {
        self.transcript.push(format!("spinner-stop {code} {message}"));
    }
}
