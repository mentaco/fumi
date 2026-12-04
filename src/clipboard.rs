//! 選択した文章をクリップボードへ書き込む（仕様4.6節）。
//!
//! 利用者が `y` で求めたときだけ書き込む。クリップボードは読まない。外部コマンドがあれば
//! それを使い、どれも使えなければ端末へOSC 52を送る。外部コマンドはワーカーで実行し、
//! OSC 52は端末出力の所有者が書く（ワーカーは端末へ直接書き込まない）。
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{
    io::{self, Write},
    process::{Command, Stdio},
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
    time::{Duration, Instant},
};

/// 外部コマンドの終了を待つ上限。超えたら止めて次の手段へ進む。
const COMMAND_TIMEOUT: Duration = Duration::from_secs(2);
/// OSC 52で送る文章の上限（バイト）。base64にすると約100 KBになる。端末側の上限で
/// 黙って捨てられないよう、超える場合は送らずに知らせる。
pub const OSC52_LIMIT: usize = 75_000;

/// クリップボードへ書き込む外部コマンド。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tool {
    pub name: String,
    pub program: String,
    pub args: Vec<String>,
}

impl Tool {
    fn new(name: &str, program: &str, args: &[&str]) -> Self {
        Self {
            name: name.into(),
            program: program.into(),
            args: args.iter().map(|&a| a.into()).collect(),
        }
    }
}

/// 試す外部コマンドを優先順に返す。Neovimのクリップボード提供元の順に合わせる。
pub fn tools(env: impl Fn(&str) -> Option<String>) -> Vec<Tool> {
    let set = |name: &str| env(name).is_some_and(|v| !v.is_empty());
    let mut tools = Vec::new();
    if cfg!(target_os = "macos") {
        tools.push(Tool::new("pbcopy", "pbcopy", &[]));
    }
    if set("WAYLAND_DISPLAY") {
        tools.push(Tool::new("wl-copy", "wl-copy", &[]));
    }
    if set("DISPLAY") {
        // xclip・xsel・wl-copyは選択を保持する子を裏に残して終了する。
        tools.push(Tool::new("xclip", "xclip", &["-selection", "clipboard"]));
        tools.push(Tool::new("xsel", "xsel", &["--clipboard", "--input"]));
    }
    if set("TMUX") {
        // `-w` は外側の端末のクリップボードにも送る（tmuxの set-clipboard に従う）。
        tools.push(Tool::new("tmux", "tmux", &["load-buffer", "-w", "-"]));
    }
    tools
}

/// 書き込みの結果。
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// 外部コマンドで書き込んだ。値はコマンド名。
    Copied(String),
    /// 使える外部コマンドがない。端末出力の所有者がOSC 52で送る。
    Terminal(String),
}

/// 外部コマンドを順に試す。成功したものがなければ `Terminal` を返す。
pub fn copy_with(tools: &[Tool], text: &str) -> Outcome {
    for tool in tools {
        if run(tool, text).unwrap_or(false) {
            return Outcome::Copied(tool.name.clone());
        }
    }
    Outcome::Terminal(text.to_owned())
}

/// コマンドの標準入力へ文章を渡す。標準出力・エラーは捨て、端末へ流さない。
/// 起動できない場合は `Err`、異常終了・時間切れは `Ok(false)`。
fn run(tool: &Tool, text: &str) -> io::Result<bool> {
    let mut child = Command::new(&tool.program)
        .args(&tool.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let written = child
        .stdin
        .take()
        .map_or(Ok(()), |mut stdin| stdin.write_all(text.as_bytes()));
    let deadline = Instant::now() + COMMAND_TIMEOUT;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(written.is_ok() && status.success());
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(false);
        }
        thread::sleep(Duration::from_millis(5));
    }
}

/// 端末へ送るOSC 52の列。tmux内ではDCSパススルーで外側の端末へ送る。
/// 本文はbase64にするため、文書内の制御文字が端末命令として届くことはない。
pub fn osc52(text: &str, tmux: bool) -> String {
    let sequence = format!("\x1b]52;c;{}\x1b\\", STANDARD.encode(text));
    if tmux {
        format!("\x1bPtmux;{}\x1b\\", sequence.replace('\x1b', "\x1b\x1b"))
    } else {
        sequence
    }
}

/// クリップボードへ渡す前に、改行とタブ以外の制御文字を除く。貼り付け先で端末命令や
/// 入力操作として解釈されないため。
pub fn clean(text: &str) -> String {
    text.chars()
        .filter(|&c| c == '\n' || c == '\t' || !c.is_control())
        .collect()
}

/// ワーカーで実行中の書き込み。新しい書き込みを始めると前の結果は捨てる。
#[derive(Default)]
pub struct Clipboard {
    pending: Option<Receiver<Outcome>>,
}

impl Clipboard {
    pub fn copy(&mut self, text: String) {
        let (sender, receiver) = mpsc::channel();
        let tools = tools(|name| std::env::var(name).ok());
        thread::spawn(move || {
            let _ = sender.send(copy_with(&tools, &text));
        });
        self.pending = Some(receiver);
    }

    /// 書き込みが終わっていれば結果を返す。
    pub fn poll(&mut self) -> Option<Outcome> {
        let receiver = self.pending.as_ref()?;
        match receiver.try_recv() {
            Ok(outcome) => {
                self.pending = None;
                Some(outcome)
            }
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                self.pending = None;
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shell(name: &str, script: &str, arg: &str) -> Tool {
        Tool {
            name: name.into(),
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script.into(), arg.into()],
        }
    }

    #[test]
    fn first_working_tool_receives_text() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out");
        let tools = [
            Tool::new("missing", "/nonexistent/fumi-clipboard", &[]),
            shell("failing", "cat >/dev/null; exit 1", ""),
            shell("fake", "cat > \"$0\"", path.to_str().unwrap()),
        ];
        assert_eq!(
            copy_with(&tools, "日本語\n- item"),
            Outcome::Copied("fake".into())
        );
        assert_eq!(std::fs::read_to_string(path).unwrap(), "日本語\n- item");
    }

    #[test]
    fn falls_back_to_terminal_when_no_tool_works() {
        let tools = [
            Tool::new("missing", "/nonexistent/fumi-clipboard", &[]),
            shell("failing", "exit 1", ""),
        ];
        assert_eq!(copy_with(&tools, "x"), Outcome::Terminal("x".into()));
        assert_eq!(copy_with(&[], "y"), Outcome::Terminal("y".into()));
    }

    #[test]
    fn tool_order_follows_environment() {
        let names = |vars: &[(&str, &str)]| -> Vec<String> {
            tools(|name| {
                vars.iter()
                    .find(|(k, _)| *k == name)
                    .map(|(_, v)| (*v).to_string())
            })
            .into_iter()
            .map(|t| t.name)
            .collect()
        };
        let mac = cfg!(target_os = "macos");
        let base: Vec<String> = if mac { vec!["pbcopy".into()] } else { vec![] };
        assert_eq!(names(&[]), base);
        assert_eq!(names(&[("DISPLAY", "")]), base, "空の値は未設定と同じ");
        let mut all = base.clone();
        all.extend(["wl-copy", "xclip", "xsel", "tmux"].map(String::from));
        assert_eq!(
            names(&[("WAYLAND_DISPLAY", "w"), ("DISPLAY", ":0"), ("TMUX", "t")]),
            all
        );
    }

    #[test]
    fn osc52_encodes_text_and_wraps_for_tmux() {
        assert_eq!(
            osc52("a\x1b]0;x\x07", false),
            "\x1b]52;c;YRtdMDt4Bw==\x1b\\"
        );
        assert_eq!(
            osc52("a", true),
            "\x1bPtmux;\x1b\x1b]52;c;YQ==\x1b\x1b\\\x1b\\"
        );
    }

    #[test]
    fn clean_keeps_newlines_and_tabs_only() {
        assert_eq!(clean("a\tb\nc\x1b[31m\u{7f}\u{85}\r"), "a\tb\nc[31m");
    }
}
