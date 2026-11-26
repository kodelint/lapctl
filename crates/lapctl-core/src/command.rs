//! Subprocess abstraction (`CommandRunner`) and deterministic fake runner for tests.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Mutex;

use crate::error::{CoreError, CoreResult};

/// Specification for an external command execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandSpec {
    /// Executable name or path.
    pub program: String,
    /// Positional arguments.
    pub args: Vec<String>,
    /// Extra environment variables.
    pub env: BTreeMap<String, String>,
    /// Optional working directory.
    pub current_dir: Option<PathBuf>,
    /// Optional bytes written to stdin.
    pub stdin: Option<Vec<u8>>,
}

impl CommandSpec {
    /// Create a command specification with no arguments.
    pub fn new(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            env: BTreeMap::new(),
            current_dir: None,
            stdin: None,
        }
    }

    /// Append a single argument.
    pub fn arg(mut self, arg: impl Into<String>) -> Self {
        self.args.push(arg.into());
        self
    }

    /// Append multiple arguments.
    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    /// Insert an environment variable.
    pub fn env(mut self, key: impl Into<String>, val: impl Into<String>) -> Self {
        self.env.insert(key.into(), val.into());
        self
    }

    /// Set the working directory.
    pub fn current_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.current_dir = Some(dir.into());
        self
    }

    /// Set stdin payload bytes.
    pub fn stdin(mut self, input: impl Into<Vec<u8>>) -> Self {
        self.stdin = Some(input.into());
        self
    }
}

/// Captured output from running a command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    /// Exit code (`0` means success).
    pub status_code: i32,
    /// Raw stdout bytes.
    pub stdout: Vec<u8>,
    /// Raw stderr bytes.
    pub stderr: Vec<u8>,
}

impl CommandOutput {
    /// Construct a successful output with UTF-8 stdout.
    pub fn ok(stdout: impl Into<Vec<u8>>) -> Self {
        Self {
            status_code: 0,
            stdout: stdout.into(),
            stderr: Vec::new(),
        }
    }

    /// Construct a failing output with exit code and stderr.
    pub fn err(status_code: i32, stderr: impl Into<Vec<u8>>) -> Self {
        Self {
            status_code,
            stdout: Vec::new(),
            stderr: stderr.into(),
        }
    }

    /// Return true when `status_code == 0`.
    pub fn success(&self) -> bool {
        self.status_code == 0
    }

    /// Decode stdout as lossy UTF-8.
    pub fn stdout_str(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    /// Decode stderr as lossy UTF-8.
    pub fn stderr_str(&self) -> String {
        String::from_utf8_lossy(&self.stderr).into_owned()
    }
}

/// Trait abstracting all external process invocations so tests can run offline and safely.
pub trait CommandRunner: Send + Sync {
    /// Execute a command and return its captured output.
    fn run(&self, spec: &CommandSpec) -> CoreResult<CommandOutput>;

    /// Locate an executable on PATH, returning its resolved path if found.
    fn which(&self, program: &str) -> Option<PathBuf>;
}

/// Real command runner backed by `std::process::Command`.
#[derive(Debug, Default)]
pub struct SystemCommandRunner;

impl CommandRunner for SystemCommandRunner {
    fn run(&self, spec: &CommandSpec) -> CoreResult<CommandOutput> {
        let mut cmd = Command::new(&spec.program);
        cmd.args(&spec.args);
        cmd.envs(&spec.env);
        if let Some(dir) = &spec.current_dir {
            cmd.current_dir(dir);
        }
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        if spec.stdin.is_some() {
            cmd.stdin(Stdio::piped());
        } else {
            cmd.stdin(Stdio::null());
        }

        let mut child = cmd.spawn().map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                CoreError::CommandNotFound {
                    program: spec.program.clone(),
                }
            } else {
                CoreError::Io {
                    path: PathBuf::from(&spec.program),
                    source: err,
                }
            }
        })?;

        if let Some(input) = &spec.stdin
            && let Some(mut stdin) = child.stdin.take()
        {
            stdin.write_all(input).map_err(|source| CoreError::Io {
                path: PathBuf::from(&spec.program),
                source,
            })?;
        }

        let output = child.wait_with_output().map_err(|source| CoreError::Io {
            path: PathBuf::from(&spec.program),
            source,
        })?;

        Ok(CommandOutput {
            status_code: output.status.code().unwrap_or(-1),
            stdout: output.stdout,
            stderr: output.stderr,
        })
    }

    fn which(&self, program: &str) -> Option<PathBuf> {
        let path_var = std::env::var_os("PATH")?;
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(program);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        None
    }
}

type FakeHandler = Box<dyn Fn(&CommandSpec) -> Option<CoreResult<CommandOutput>> + Send + Sync>;

/// In-memory fake [`CommandRunner`] for offline unit and integration tests.
#[derive(Default)]
pub struct FakeCommandRunner {
    binaries: Mutex<BTreeMap<String, PathBuf>>,
    stubs: Mutex<Vec<FakeHandler>>,
    recorded: Mutex<Vec<CommandSpec>>,
}

impl std::fmt::Debug for FakeCommandRunner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeCommandRunner").finish_non_exhaustive()
    }
}

impl FakeCommandRunner {
    /// Create an empty fake runner.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a binary as available via [`CommandRunner::which`].
    pub fn with_binary(self, program: impl Into<String>, path: impl Into<PathBuf>) -> Self {
        self.add_binary(program, path);
        self
    }

    /// Register a binary as available via [`CommandRunner::which`] by shared reference.
    pub fn add_binary(&self, program: impl Into<String>, path: impl Into<PathBuf>) {
        if let Ok(mut map) = self.binaries.lock() {
            map.insert(program.into(), path.into());
        }
    }

    /// Register a static response for an exact `(program, args)` match.
    pub fn on_exact(&self, program: &str, args: &[&str], output: CommandOutput) {
        let prog = program.to_string();
        let expected_args: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
        self.on_handler(move |spec| {
            if spec.program == prog && spec.args == expected_args {
                Some(Ok(output.clone()))
            } else {
                None
            }
        });
    }

    /// Register a static response when `program` matches and `args` starts with `prefix`.
    pub fn on_prefix(&self, program: &str, prefix: &[&str], output: CommandOutput) {
        let prog = program.to_string();
        let expected_prefix: Vec<String> = prefix.iter().map(|s| (*s).to_string()).collect();
        self.on_handler(move |spec| {
            if spec.program == prog
                && spec.args.len() >= expected_prefix.len()
                && spec.args[..expected_prefix.len()] == expected_prefix[..]
            {
                Some(Ok(output.clone()))
            } else {
                None
            }
        });
    }

    /// Register a dynamic handler inspected in reverse registration order (latest wins).
    pub fn on_handler<F>(&self, handler: F)
    where
        F: Fn(&CommandSpec) -> Option<CoreResult<CommandOutput>> + Send + Sync + 'static,
    {
        if let Ok(mut stubs) = self.stubs.lock() {
            stubs.push(Box::new(handler));
        }
    }

    /// Return a snapshot of every command invoked so far.
    pub fn recorded(&self) -> Vec<CommandSpec> {
        self.recorded
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// Clear the recorded command history.
    pub fn clear_recorded(&self) {
        if let Ok(mut guard) = self.recorded.lock() {
            guard.clear();
        }
    }
}

impl CommandRunner for FakeCommandRunner {
    fn run(&self, spec: &CommandSpec) -> CoreResult<CommandOutput> {
        if let Ok(mut guard) = self.recorded.lock() {
            guard.push(spec.clone());
        }
        if let Ok(stubs) = self.stubs.lock() {
            for handler in stubs.iter().rev() {
                if let Some(res) = handler(spec) {
                    return res;
                }
            }
        }
        Err(CoreError::CommandFailed {
            program: spec.program.clone(),
            code: 127,
            stderr: format!(
                "no fake stub registered for `{} {}`",
                spec.program,
                spec.args.join(" ")
            ),
        })
    }

    fn which(&self, program: &str) -> Option<PathBuf> {
        self.binaries
            .lock()
            .ok()
            .and_then(|map| map.get(program).cloned())
    }
}
