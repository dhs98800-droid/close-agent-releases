//! unified_exec：一次请求驱动、句柄化的子进程执行。
//!
//! the reference implementation 的 unified_exec 把「起进程 → 轮询状态 → 取输出 → 收尾」拆成几个可重复
//! 调用的步骤，而不是一次性 std::process::Command::output。本模块给出 Close 侧的
//! 最小实现：调用方构造 [ExecRequest]，拿到 [ExecHandle] 后自己按节奏 [poll]，
//! 需要中止时 [kill]，输出通过有界缓冲随时可读。
//!
//! # 设计约束
//!
//! - **非阻塞**：[poll] 只做 try_wait 加读缓冲，从不直接读管道，因此不会因为
//!   子进程「先写满管道再干活」而死锁。管道由两个后台线程搬运（stdout / stderr），
//!   stdin 也由独立线程写入。
//! - **有界输出**：每个通道只保留前一半加后一半字节，中间用显式标记说明省略了
//!   多少字节（见 [truncate_output]）。UTF-8 边界不会被切断。
//! - **不 unwrap**：所有函数返回 [Result]；纯逻辑（截断、超时计算）不碰进程。
//!
//! # 平台边界与已知局限
//!
//! 0. **平台独有后端默认不编译**。真 PTY 依赖 libc，只有开启 `platform-native`
//!    feature 才编进来；默认构建里 pty = true 统一返回 [Error::Unsupported]，三个
//!    平台行为一致（管道 + 路径白名单），非 PTY 路径完全不受影响。
//! 1. **PTY 是假的**（platform-native + unix 除外）。pty = true 在 macOS / Linux 上走真 PTY：
//!    posix_openpt + grantpt + unlockpt + ptsname 拿到 master/slave，子进程的
//!    stdin/stdout/stderr 全部接到 slave，父进程只读 master（O_NONBLOCK + poll(2)，
//!    由后台线程搬进同一个有界缓冲）。因此行缓冲、终端 echo、isatty()、SIGWINCH
//!    都是真的。窗口大小默认 24x80，用 [ExecHandle::resize]（ioctl TIOCSWINSZ）改。
//!    非 unix 平台仍然返回 [Error::Unsupported]：那里没有 PTY 后端，用管道冒充
//!    TTY 属于伪装支持，本模块拒绝伪装。
//! 2. **进程组**：unix 下 [start] 让子进程成为新进程组的组长（管道模式用
//!    process_group(0)，PTY 模式由子进程自己 setsid()，两种方式都保证 pgid == pid），
//!    [kill] 用 kill(-pgid, SIGKILL) 连带杀掉它派生的孙进程。close-core 不依赖
//!    libc crate，所以该符号以 extern "C" 直接声明（unix 目标上 libc 恒由 std
//!    链入；同 crate 的 util::raise_fd_limit 用的就是这种写法）。进程组不可用或
//!    调用失败时降级为 std::process::Child::kill，此时**只杀直接子进程**，孙进程
//!    会存活。非 unix 目标没有进程组语义，永远走这条降级路径。
//! 3. **只发 SIGKILL**，没有 SIGTERM → 宽限期 → SIGKILL 的优雅升级。
//! 4. **stdout / stderr 分开缓冲**（管道模式），不保留两者的交错顺序。PTY 模式
//!    下两者在 master 上已经合流，字节一律进 stdout 缓冲，stderr 缓冲恒为空。
//! 5. 子进程退出后，[poll] 最多等 [DRAIN_GRACE] 让读线程把管道里剩余的数据搬进
//!    缓冲；若孙进程继承了 stdout 而迟迟不退出，剩余数据会在之后的 poll 里继续
//!    汇入，**不会阻塞调用方**。
//! 6. background = true 只关闭 deadline 判定，不改变进程生命周期与输出采集：
//!    调用方仍然必须自己 [kill]，否则句柄悬挂。
//! 7. **管道模式下**子进程的 stdio 是管道不是 TTY，因此依赖 isatty 的行缓冲 /
//!    彩色输出探测会看到 not-a-tty 的行为；pty = true 才是真终端。PTY 下没有
//!    「关 master 表达 EOF」这条路（关掉 master 等于挂断整个会话），所以 req.stdin
//!    的内容只是「敲进去的字节」，不附带 EOF。

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

/// 子进程退出后，等待读线程把管道里剩余数据搬进缓冲的上限。
///
/// 正常子进程在这个窗口内远早于上限就 EOF 了；之所以不无限等，是因为一个继承了
/// stdout 的后台孙进程会让管道永远不关，无限等就等于把 [poll] 变成阻塞调用。
pub const DRAIN_GRACE: Duration = Duration::from_millis(250);

/// [start] 未显式给出输出上限时的默认值（每通道 64 KiB）。
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 64 * 1024;

/// 一次执行请求。
///
/// 字段都是公开的，调用方按需填充；[ExecRequest::new] 给出可用的默认值。
#[derive(Debug, Clone)]
pub struct ExecRequest {
    /// 可执行文件名或路径。空白字符串会被 [Error::EmptyProgram] 拒绝。
    pub program: String,
    /// 传给程序的参数（不经过 shell，按 argv 原样传递）。
    pub args: Vec<String>,
    /// 工作目录。Some 时启动前会校验它确实是一个存在的目录，
    /// 否则返回 [Error::Cwd]（比等 spawn 报一个笼统的 NotFound 更好定位）。
    pub cwd: Option<PathBuf>,
    /// 追加到子进程环境里的键值对。**不清空**继承来的环境，否则连 PATH 都没了。
    pub env: Vec<(String, String)>,
    /// 可选的标准输入内容，按 UTF-8 字节写入后立即关闭管道（子进程能读到 EOF）。
    pub stdin: Option<String>,
    /// 超时毫秒数。0 表示不设超时。超时只由 [poll] 汇报为 [Poll::TimedOut]，
    /// 不会自动杀进程 —— 收尾由调用方决定。
    pub timeout_ms: u64,
    /// 是否请求 PTY。unix（macOS / Linux）上是真 PTY（见 [start] 的文档）；
    /// 非 unix 平台返回 [Error::Unsupported]。
    pub pty: bool,
    /// 后台执行：关闭 [poll] 的 deadline 判定（进程照常跑、输出照常采集）。
    pub background: bool,
    /// 每个输出通道（stdout / stderr 各算一个）保留的最大字节数。0 表示不保留输出。
    pub max_output_bytes: usize,
}

impl Default for ExecRequest {
    fn default() -> Self {
        Self {
            program: String::new(),
            args: Vec::new(),
            cwd: None,
            env: Vec::new(),
            stdin: None,
            timeout_ms: 0,
            pty: false,
            background: false,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
        }
    }
}

impl ExecRequest {
    /// 构造一个只指定程序的请求；其余字段取默认值（无超时、无 pty、前台、64 KiB 上限）。
    pub fn new(program: impl Into<String>) -> Self {
        Self { program: program.into(), ..Self::default() }
    }
}

/// unified_exec 的错误类型。
///
/// 每个变体都带足够的上下文，方便调用方（或模型）直接照着修：
/// 空命令、平台不支持、cwd 不可用、spawn 失败、以及其余 IO 故障。
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// program 为空或只有空白。
    #[error("unified_exec: program must not be empty")]
    EmptyProgram,
    /// 当前平台/构建不支持这项能力（目前只有 pty）。
    #[error("unified_exec: this build does not support {0}")]
    Unsupported(&'static str),
    /// cwd 不存在或不是目录。
    #[error("unified_exec: working directory {path} is unavailable: {source}")]
    Cwd {
        /// 请求里的目录（原样回显，便于对照）。
        path: String,
        /// 底层 IO 错误（NotFound / 不是目录）。
        #[source]
        source: std::io::Error,
    },
    /// 进程起不来（程序不存在、没有执行权限等）。
    #[error("unified_exec: failed to start {program}: {source}")]
    Spawn {
        /// 请求里的程序名。
        program: String,
        /// spawn 返回的错误。
        #[source]
        source: std::io::Error,
    },
    /// 读取输出或创建后台线程失败。
    #[error("unified_exec: {0}")]
    Io(#[from] std::io::Error),
    /// 后台线程没起来（比如线程数触顶）。
    #[error("unified_exec: failed to create the {what} thread: {source}")]
    Thread {
        /// 线程用途（stdout / stderr / stdin）。
        what: &'static str,
        /// 底层 IO 错误。
        #[source]
        source: std::io::Error,
    },
}

/// 本模块的 Result 别名。
pub type Result<T> = std::result::Result<T, Error>;

/// [poll] 的一次观察结果。
///
/// [Poll::TimedOut] 表示「仍在运行，但已越过 deadline」，不是终态：进程可能随后
/// 自己退出，下次 poll 就会变成 [Poll::Exited]。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Poll {
    /// 进程还在跑，且（若设了 deadline）没到期。
    Running,
    /// 进程已退出。code 为 None 表示被信号终结（unix 上是常见情况）。
    Exited {
        /// 退出码；被信号杀掉时为 None。
        code: Option<i32>,
    },
    /// 已越过 timeout_ms，但进程仍在运行。调用方通常接着调用 [kill]。
    TimedOut,
}

impl Poll {
    /// 是否已经有终态退出信息。
    pub fn is_exited(&self) -> bool {
        matches!(self, Poll::Exited { .. })
    }

    /// 退出码（仅在 [Poll::Exited] 且正常退出时是 Some）。
    pub fn exit_code(&self) -> Option<i32> {
        match self {
            Poll::Exited { code } => *code,
            _ => None,
        }
    }
}

/// 截断后的输出。
///
/// text 已经插好省略标记；kept_bytes / omitted_bytes 是字节口径的账，
/// 便于调用方在上层再决策（比如据此提示模型去读文件而不是翻日志）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TruncatedOutput {
    /// 可直接展示的文本（头 + 省略标记 + 尾）。
    pub text: String,
    /// 实际保留的字节数（已扣掉为对齐 UTF-8 边界而丢掉的字节）。
    pub kept_bytes: usize,
    /// 被省略的字节数，和 text 里的标记数字一致。
    pub omitted_bytes: usize,
}

impl TruncatedOutput {
    /// 是否发生了截断。
    pub fn is_truncated(&self) -> bool {
        self.omitted_bytes > 0
    }
}

/// 一个在跑的（或已结束的）执行句柄。
///
/// stdout / stderr 是各自独立的有界缓冲，可随时通过 [ExecHandle::stdout] /
/// [ExecHandle::stderr] 读取，不必等进程退出。
///
/// 句柄 Drop 时不会杀进程：std::process::Child 的既定语义是「不 wait 也不 kill」。
/// 需要收尾就显式 [kill]，否则会留下一个孤儿进程和两个读线程。
#[derive(Debug)]
pub struct ExecHandle {
    /// 本次执行的唯一 id（exec-本进程pid-序号），便于日志里对齐。
    pub id: String,
    /// 直接子进程。公开出来是为了让调用方在必要时拿到 pid 或自己做 try_wait。
    pub child: Child,
    /// 挂钟启动时刻。
    pub started_at: SystemTime,
    /// 挂钟退出时刻；未退出为 None。
    pub ended_at: Option<SystemTime>,
    /// 单调时钟起点，用于 deadline 比较（挂钟可能被 NTP 拨动）。
    start_instant: Instant,
    /// 实际运行时长（退出后才有值）。
    ran_for: Option<Duration>,
    /// 请求里的超时（0 = 不设）。
    timeout_ms: u64,
    /// 请求里是否声明为后台执行（关闭 deadline 判定）。
    background: bool,
    /// 本次执行是否跑在 PTY 上（[ExecRequest::pty] 的落地结果）。
    ///
    /// true 时 stdout / stderr 在 master 上合流，字节都进 stdout 缓冲，
    /// stderr 缓冲恒为空；也只有这种句柄支持 [ExecHandle::resize]。
    pub pty: bool,
    /// PTY master（platform-native + unix only）。句柄活着期间一直持有，
    /// [ExecHandle::resize] 从这里拿 fd；它也是「会话仍然连着」的凭据 —— drop 它
    /// 等于挂断终端。
    pty_master: Option<std::fs::File>,
    /// 有界 stdout 缓冲，与读线程共享。
    stdout_buf: Arc<Mutex<OutputBuffer>>,
    /// 有界 stderr 缓冲，与读线程共享。
    stderr_buf: Arc<Mutex<OutputBuffer>>,
    /// 后台搬运线程（stdout / stderr / stdin）。
    threads: Vec<ThreadSlot>,
    /// 缓存下来的退出状态，保证 poll 幂等。
    status: Option<ExitStatus>,
}

impl ExecHandle {
    /// 进程 id。
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// 已运行时长：退出后是全程时长，未退出则持续增长。
    pub fn duration(&self) -> Duration {
        self.ran_for.unwrap_or_else(|| self.start_instant.elapsed())
    }

    /// 改窗口大小（rows 行 × cols 列），走 ioctl(master, TIOCSWINSZ)。
    ///
    /// 只有 pty = true 的句柄可 resize；管道模式返回 [Error::Unsupported]（管道没有
    /// 窗口概念，静默成功才是撒谎）。默认构建与非 unix 平台没有 PTY 后端，同样返回
    /// [Error::Unsupported]。内核允许 0，此时窗口变成 0x0（很多程序会当成「未知」），
    /// 本函数不做钳制，原样下发。
    ///
    /// 顺带说明：改大小本身会让内核给前台进程组发 SIGWINCH，但 shell 在 -c 模式下
    /// 通常不装 handler，所以不要指望目标程序一定重绘。
    pub fn resize(&self, rows: u16, cols: u16) -> Result<()> {
        pty::resize(self.pty_master.as_ref(), rows, cols)
    }

    /// stdout 的当前内容（有界，含省略标记）。随时可读，不要求进程已退出。
    pub fn stdout(&self) -> TruncatedOutput {
        lock(&self.stdout_buf).rendered()
    }

    /// stderr 的当前内容（有界，含省略标记）。
    pub fn stderr(&self) -> TruncatedOutput {
        lock(&self.stderr_buf).rendered()
    }

    /// stdout 累计收到的字节数（截断前的总量）。
    pub fn captured_stdout_bytes(&self) -> u64 {
        lock(&self.stdout_buf).total
    }

    /// stderr 累计收到的字节数（截断前的总量）。
    pub fn captured_stderr_bytes(&self) -> u64 {
        lock(&self.stderr_buf).total
    }

    /// 记下终态并尽量把管道里剩余的数据收进来。
    fn finish(&mut self, status: ExitStatus) {
        self.status = Some(status);
        self.ended_at = Some(SystemTime::now());
        self.ran_for = Some(self.start_instant.elapsed());
        self.drain(DRAIN_GRACE);
    }

    /// 有上限地等读线程结束，然后 join。
    ///
    /// 之所以加时限：子进程可能把 stdout 交给一个后台孙进程继承，管道迟迟不关。
    /// 到点就放弃等待，剩下的数据留给后续 poll 的 settle 惰性收尾。
    fn drain(&mut self, grace: Duration) {
        let deadline = Instant::now() + grace;
        loop {
            for slot in self.threads.iter_mut() {
                slot.try_join();
            }
            if self.threads.iter().all(|slot| slot.is_joined()) {
                return;
            }
            if Instant::now() >= deadline {
                return;
            }
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// 只做「已经结束的线程就 join」，绝不等待。
    fn settle(&mut self) {
        for slot in self.threads.iter_mut() {
            slot.try_join();
        }
    }
}

/// 启动一个进程并返回句柄。调用方随后自己 [poll]，需要中止时 [kill]。
///
/// # PTY（pty = true）
///
/// unix（macOS / Linux）上是**真 PTY**：posix_openpt + grantpt + unlockpt + ptsname
/// 拿到 master/slave，stdin/stdout/stderr 三个 stdio 都指向 slave，子进程在 exec
/// 前 setsid() 再对 stdin 做 ioctl(TIOCSCTTY)，于是它是新会话的首领、拥有控制
/// 终端，isatty(0/1/2) 全为真。master 设 O_NONBLOCK，由后台线程 poll(2) + read
/// 搬进有界缓冲，所以 [poll] 依旧不阻塞。初始窗口 24x80，之后用
/// [ExecHandle::resize] 改。
///
/// 之所以不顺手用 openpty(3)：它 glibc < 2.34 上位于 libutil，只链 libc 会链接
/// 失败；posix_openpt 这一族全在 libc 里，macOS 与 Linux 都能直接用。
///
/// 非 unix 平台直接返回 [Error::Unsupported]：那里没有 PTY 后端，用管道冒充终端
/// 只能骗过自己（行缓冲、SIGWINCH、终端 echo、isatty() 全都不成立）。
///
/// # 错误
///
/// - [Error::EmptyProgram]：program 为空或只有空白。
/// - [Error::Cwd]：cwd 不存在或不是目录。
/// - [Error::Spawn]：程序起不来（不存在、无执行权限……）。
/// - [Error::Unsupported]：非 unix 平台上 pty = true（unix 走真 PTY）。
/// - [Error::Thread]：管道搬运线程创建失败（此时子进程已被收掉，不会泄漏）。
pub fn start(req: ExecRequest) -> Result<ExecHandle> {
    let program = req.program.trim().to_string();
    if program.is_empty() {
        return Err(Error::EmptyProgram);
    }
    if let Some(dir) = req.cwd.as_ref() {
        ensure_dir(dir)?;
    }

    let mut cmd = Command::new(&program);
    cmd.args(&req.args);
    if let Some(dir) = req.cwd.as_ref() {
        cmd.current_dir(dir);
    }
    spawn_handle(cmd, req)
}

/// 适配器：用调用方**已经构造好**的 [Command] 启动，其余语义与 [start] 完全一致。
///
/// 存在的理由：策略必须在构造期就烙进 Command。`sandbox::command` 会做程序允许
/// 列表、脚本筛查、环境清洗（env_clear + 白名单环境），这些都写在 Command 上，
/// 无法事后复制到另一个 Command 里。如果让 unified_exec 自己 `Command::new`
/// 一次，沙箱就被绕过了。所以这里接受一个现成的 Command：谁需要策略，谁负责
/// 在构造时套上策略。
///
/// req 中仍然生效的字段：cwd（覆盖 Command 上已有的工作目录）、env、stdin、
/// timeout_ms、background、max_output_bytes、pty（见 [start] 的文档）。被忽略的
/// 字段：program / args（以 cmd 为准）、以及 cmd 上原有的 stdio 设置 —— PTY 模式
/// 必须由本模块接管三个 stdio，否则子进程拿不到 slave。
pub fn start_prepared(mut cmd: Command, req: ExecRequest) -> Result<ExecHandle> {
    if let Some(dir) = req.cwd.as_ref() {
        ensure_dir(dir)?;
        cmd.current_dir(dir);
    }
    spawn_handle(cmd, req)
}

/// [start] 与 [start_prepared] 的共同后半段：按 pty 分流到两条真实实现。
///
/// 两条路都遵守同一条对外契约：起进程 → 后台线程搬运输出 → 句柄交还调用方；
/// 差别只在「子进程看到的是管道还是终端」。
fn spawn_handle(cmd: Command, req: ExecRequest) -> Result<ExecHandle> {
    if req.pty {
        return pty::start(cmd, req);
    }
    spawn_handle_pipe(cmd, req)
}

/// 管道模式：配 stdio、进进程组、spawn、起 stdout / stderr / stdin 三个搬运线程，
/// 然后把句柄交给调用方。
fn spawn_handle_pipe(mut cmd: Command, req: ExecRequest) -> Result<ExecHandle> {
    let program = cmd.get_program().to_string_lossy().into_owned();
    cmd.stdin(if req.stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in &req.env {
        cmd.env(key, value);
    }
    process_group::configure(&mut cmd);

    let started_at = SystemTime::now();
    let start_instant = Instant::now();
    let mut child = cmd
        .spawn()
        .map_err(|source| Error::Spawn { program, source })?;

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let stdin_pipe = child.stdin.take();

    let max_bytes = req.max_output_bytes;
    let stdout_buf = Arc::new(Mutex::new(OutputBuffer::new(max_bytes)));
    let stderr_buf = Arc::new(Mutex::new(OutputBuffer::new(max_bytes)));

    let mut threads: Vec<ThreadSlot> = Vec::with_capacity(3);
    if let Some(pipe) = stdout_pipe {
        let slot = bind_thread(&mut child, spawn_reader("stdout", pipe, Arc::clone(&stdout_buf)))?;
        threads.push(slot);
    }
    if let Some(pipe) = stderr_pipe {
        let slot = bind_thread(&mut child, spawn_reader("stderr", pipe, Arc::clone(&stderr_buf)))?;
        threads.push(slot);
    }
    if let (Some(payload), Some(pipe)) = (req.stdin, stdin_pipe) {
        let slot = bind_thread(&mut child, spawn_stdin_writer(payload, pipe))?;
        threads.push(slot);
    }

    Ok(ExecHandle {
        id: next_id(),
        child,
        started_at,
        ended_at: None,
        start_instant,
        ran_for: None,
        timeout_ms: req.timeout_ms,
        background: req.background,
        pty: false,
        pty_master: None,
        stdout_buf,
        stderr_buf,
        threads,
        status: None,
    })
}

/// 观察一次进度。**非阻塞**：只做 try_wait 加上读一把内存里的缓冲。
///
/// 进程退出后返回 [Poll::Exited]，并且这个结果可以反复取（幂等）；退出时还会
/// 在 [DRAIN_GRACE] 内等读线程把管道里剩下的字节搬完，所以第一次拿到 Exited
/// 时通常已经能读到完整输出。
///
/// 若设了 timeout_ms 且已越过、进程仍在跑，返回 [Poll::TimedOut] —— 它不杀进程，
/// 由调用方决定是继续等还是 [kill]。background = true 的请求不做这项判定。
///
/// PTY 模式同理：master 由后台线程用 poll(2) + 非阻塞 read 搬进 stdout 缓冲，
/// [poll] 只是读内存里的缓冲，不直接碰 fd，所以不会因为终端静默而卡住。
pub fn poll(handle: &mut ExecHandle) -> Result<Poll> {
    if let Some(status) = handle.status {
        // 已经收过尾：只做不阻塞的惰性收拢，避免每次 poll 都睡满 DRAIN_GRACE。
        handle.settle();
        return Ok(Poll::Exited { code: status.code() });
    }

    match handle.child.try_wait() {
        Ok(Some(status)) => {
            handle.finish(status);
            Ok(Poll::Exited { code: status.code() })
        }
        Ok(None) => {
            let elapsed = handle.start_instant.elapsed();
            if !handle.background && has_timed_out(elapsed, handle.timeout_ms) {
                Ok(Poll::TimedOut)
            } else {
                Ok(Poll::Running)
            }
        }
        Err(source) => Err(Error::Io(source)),
    }
}

/// 终止进程并收尾（等待 + 收割 + 把输出收干净）。
///
/// unix 下先按进程组发 SIGKILL（见模块文档第 2 条），失败则降级为只杀直接子进程；
/// 非 unix 目标直接走降级路径。对**已经退出**的句柄调用是空操作（幂等），
/// 只会补一次不阻塞的收尾。
///
/// PTY 模式下同样杀整个进程组 —— 这也正是 PTY 里「Ctrl-C 之后 shell 的孙进程跟着
/// 走」的机制。唯一的边角情况：spawn 刚返回、子进程还没跑到 setsid 时 kill(-pid)
/// 会 ESRCH，此时自动降级为 Child::kill（只杀直接子进程）。
///
/// kill 只发 SIGKILL，没有 SIGTERM 宽限期。
pub fn kill(handle: &mut ExecHandle) -> Result<()> {
    if handle.status.is_some() {
        handle.settle();
        return Ok(());
    }

    let group = process_group::terminate(&mut handle.child);
    // 无论进程组那一步结果如何，都补一次直接 kill：进程组已消失而子进程还在的
    // 边角情况下，这是唯一能保证句柄不悬挂的动作。
    let direct = handle.child.kill();
    match (group, direct) {
        (Ok(()), _) => {}
        // 进程组 kill 失败但直接 kill 成功：已降级，属于可接受路径。
        (Err(_), Ok(())) => {}
        (Err(_), Err(source)) => return Err(Error::Io(source)),
    }

    let status = handle.child.wait().map_err(Error::Io)?;
    handle.finish(status);
    Ok(())
}

/// 纯函数：按字节上限保留**头 + 尾**，中间插入说明省略了多少字节的标记。
///
/// - bytes.len() <= max_bytes 时原样返回，不做任何标记。
/// - 否则头保留 max_bytes / 2、尾保留剩余部分；为不切断 UTF-8 字符，切点会向内
///   回退到字符边界，被回退掉的字节计入 omitted_bytes。
/// - max_bytes = 0 时不保留任何内容，omitted_bytes 等于全长。
///
/// 不依赖任何进程，纯逻辑，可单独测试。
pub fn truncate_output(bytes: &[u8], max_bytes: usize) -> TruncatedOutput {
    if bytes.len() <= max_bytes {
        return TruncatedOutput {
            text: String::from_utf8_lossy(bytes).into_owned(),
            kept_bytes: bytes.len(),
            omitted_bytes: 0,
        };
    }
    let head_cap = max_bytes / 2;
    let tail_cap = max_bytes - head_cap;
    let head = &bytes[..head_cap];
    let tail = &bytes[bytes.len() - tail_cap..];
    render_truncated(head, tail, bytes.len())
}

/// 纯函数：elapsed 是否已越过 timeout_ms。timeout_ms = 0 表示不设超时，永远 false。
pub fn has_timed_out(elapsed: Duration, timeout_ms: u64) -> bool {
    if timeout_ms == 0 {
        return false;
    }
    elapsed >= Duration::from_millis(timeout_ms)
}

/// 纯函数：距离超时还剩多久。不设超时（0）或已超时返回 None。
///
/// 与 [has_timed_out] 自洽：timeout_ms > 0 时，has_timed_out 为 true 当且仅当
/// timeout_remaining 为 None。
pub fn timeout_remaining(elapsed: Duration, timeout_ms: u64) -> Option<Duration> {
    if timeout_ms == 0 {
        return None;
    }
    Duration::from_millis(timeout_ms).checked_sub(elapsed)
}

// ---------------------------------------------------------------------------
// 输出缓冲
// ---------------------------------------------------------------------------

/// 头 + 尾的有界字节缓冲。
///
/// 写入先填 head，填满后进 tail 环形队列并从头挤出。这样内存恒定为
/// head_cap + tail_cap，且永远不会因为「输出太多」把调用方 OOM 掉。
#[derive(Debug)]
struct OutputBuffer {
    head: Vec<u8>,
    tail: VecDeque<u8>,
    head_cap: usize,
    tail_cap: usize,
    /// 累计收到多少字节（截断前的真相）。
    total: u64,
}

impl OutputBuffer {
    fn new(max_bytes: usize) -> Self {
        let head_cap = max_bytes / 2;
        let tail_cap = max_bytes - head_cap;
        Self {
            head: Vec::with_capacity(head_cap),
            tail: VecDeque::with_capacity(tail_cap),
            head_cap,
            tail_cap,
            total: 0,
        }
    }

    fn push(&mut self, chunk: &[u8]) {
        if chunk.is_empty() {
            return;
        }
        self.total = self.total.saturating_add(chunk.len() as u64);

        let mut rest = chunk;
        let head_room = self.head_cap.saturating_sub(self.head.len());
        if head_room > 0 {
            let take = head_room.min(rest.len());
            self.head.extend_from_slice(&rest[..take]);
            rest = &rest[take..];
        }
        if rest.is_empty() || self.tail_cap == 0 {
            return;
        }
        self.tail.extend(rest.iter().copied());
        let overflow = self.tail.len().saturating_sub(self.tail_cap);
        if overflow > 0 {
            self.tail.drain(..overflow);
        }
    }

    fn rendered(&self) -> TruncatedOutput {
        let tail: Vec<u8> = self.tail.iter().copied().collect();
        let total = usize::try_from(self.total).unwrap_or(usize::MAX);
        if self.head.len() + tail.len() >= total {
            // v3.0.6 (P1): the head ends at an arbitrary BYTE (half the budget),
            // so a multi-byte character can straddle head/tail. Decoding the two
            // halves separately turned that character into replacement glyphs --
            // "中文" became three U+FFFD -- even though nothing was omitted.
            // Nothing is lost here, so the bytes are joined and decoded ONCE.
            let mut all = Vec::with_capacity(self.head.len() + tail.len());
            all.extend_from_slice(&self.head);
            all.extend_from_slice(&tail);
            return TruncatedOutput {
                text: String::from_utf8_lossy(&all).into_owned(),
                kept_bytes: total,
                omitted_bytes: 0,
            };
        }
        render_truncated(&self.head, &tail, total)
    }
}

/// 拼出「头 + 省略标记 + 尾」，切点对齐 UTF-8 字符边界。
fn render_truncated(head: &[u8], tail: &[u8], total_len: usize) -> TruncatedOutput {
    let head = utf8_head_prefix(head);
    let tail = utf8_tail_suffix(tail);
    let kept = head.len() + tail.len();
    let omitted = total_len.saturating_sub(kept);

    let mut text = String::from_utf8_lossy(head).into_owned();
    text.push_str(&format!("\n...[unified_exec truncated: {omitted} bytes omitted]...\n"));
    text.push_str(&String::from_utf8_lossy(tail));

    TruncatedOutput { text, kept_bytes: kept, omitted_bytes: omitted }
}

/// 取 bytes 里最长的、以合法 UTF-8 字符边界结尾的前缀。
fn utf8_head_prefix(bytes: &[u8]) -> &[u8] {
    match std::str::from_utf8(bytes) {
        Ok(_) => bytes,
        Err(e) => &bytes[..e.valid_up_to()],
    }
}

/// 取 bytes 里最长的、以合法 UTF-8 字符边界开头的后缀。
///
/// 丢弃点最多出现在开头 1..=3 字节处（一个被截断的多字节字符的残片）。如果整体
/// 都不是合法 UTF-8（二进制输出），返回空切片 —— 宁可整段计入「已省略」，
/// 也不要往文本里塞替换字符冒充内容。
fn utf8_tail_suffix(bytes: &[u8]) -> &[u8] {
    let max_skip = bytes.len().min(3);
    for skip in 0..=max_skip {
        if std::str::from_utf8(&bytes[skip..]).is_ok() {
            return &bytes[skip..];
        }
    }
    &bytes[bytes.len()..]
}

// ---------------------------------------------------------------------------
// 管道搬运线程
// ---------------------------------------------------------------------------

/// 一个后台线程的「已结束」标志加 join 句柄。
///
/// 用标志而不是直接 join，是为了能区分「线程已经自己结束，join 立刻返回」和
/// 「线程还卡在管道上」——后者绝不能 join，否则会把调用方一起拖死。
#[derive(Debug)]
struct ThreadSlot {
    done: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl ThreadSlot {
    fn is_joined(&self) -> bool {
        self.handle.is_none()
    }

    /// 线程自己声明结束了才 join（因此不会阻塞）。
    fn try_join(&mut self) {
        if self.handle.is_some() && self.done.load(Ordering::Acquire) {
            if let Some(handle) = self.handle.take() {
                // 线程体内的 panic 只影响该读线程，不该传染给调用方。
                let _ = handle.join();
            }
        }
    }
}

/// 起一个线程把 pipe 读进共享缓冲。
fn spawn_reader<R>(what: &'static str, mut pipe: R, sink: Arc<Mutex<OutputBuffer>>) -> Result<ThreadSlot>
where
    R: Read + Send + 'static,
{
    let done = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&done);
    let handle = thread::Builder::new()
        .name(format!("unified_exec-{what}"))
        .spawn(move || {
            let mut chunk = [0u8; 8192];
            loop {
                match pipe.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => lock(&sink).push(&chunk[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    // 管道断开（子进程退出或被 kill）：已读到的部分保留，线程正常结束。
                    Err(_) => break,
                }
            }
            flag.store(true, Ordering::Release);
        })
        .map_err(|source| Error::Thread { what, source })?;
    Ok(ThreadSlot { done, handle: Some(handle) })
}

/// 起一个线程写 stdin 然后关管道，让子进程读到 EOF。
///
/// 必须异步：子进程若一直不读 stdin，同步 write_all 会在管道缓冲（通常 64 KiB）
/// 满了之后阻塞，start 就永远回不来。
fn spawn_stdin_writer(payload: String, mut pipe: std::process::ChildStdin) -> Result<ThreadSlot> {
    let done = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&done);
    let handle = thread::Builder::new()
        .name("unified_exec-stdin".to_string())
        .spawn(move || {
            // 子进程提前退出时 write 会失败，属于正常收敛路径，不往上抛。
            let _ = pipe.write_all(payload.as_bytes());
            let _ = pipe.flush();
            drop(pipe);
            flag.store(true, Ordering::Release);
        })
        .map_err(|source| Error::Thread { what: "stdin", source })?;
    Ok(ThreadSlot { done, handle: Some(handle) })
}

/// 线程起不来时把已经 spawn 的子进程收掉，避免留下一个没有出口的进程。
fn bind_thread(child: &mut Child, spawned: Result<ThreadSlot>) -> Result<ThreadSlot> {
    spawned.or_else(|err| {
        let _ = child.kill();
        let _ = child.wait();
        Err(err)
    })
}

// ---------------------------------------------------------------------------
// 进程组（unix 才有；PTY 与管道两条路都走它）
// ---------------------------------------------------------------------------

#[cfg(unix)]
mod process_group {
    use super::*;

    /// 把子进程放进它自己的进程组（组长即子进程），这样一次 kill(-pgid) 能连带
    /// 收掉它派生的孙进程。
    pub(crate) fn configure(cmd: &mut Command) {
        use std::os::unix::process::CommandExt;
        let _ = cmd.process_group(0);
    }

    /// unix：按进程组发 SIGKILL。
    ///
    /// kill(2) 是 C 符号，close-core 不依赖 libc crate，所以这里直接 extern "C"
    /// 声明 —— unix 目标上 libc 由 std 恒定链入，不需要额外依赖（同 crate
    /// util::raise_fd_limit 里的 getrlimit 就是这么写的）。若进程组已消失或调用
    /// 失败，返回 IO 错误，由 [kill] 降级为直接杀子进程。
    pub(crate) fn terminate(child: &mut Child) -> Result<()> {
        extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        /// POSIX 上 SIGKILL 在 macOS 与 Linux 两个 ABI 里都是 9。
        const SIGKILL: i32 = 9;

        let pid = child.id();
        let signed = i32::try_from(pid)
            .map_err(|_| Error::Unsupported("process id is outside the i32 range of kill(2)"))?;
        if signed == 0 {
            return Err(Error::Unsupported("process id is 0, so the process group cannot be resolved"));
        }

        // start 时用了 process_group(0)，组 id 等于子进程 pid，故目标写 -pid。
        let rc = unsafe { kill(-signed, SIGKILL) };
        if rc == 0 {
            Ok(())
        } else {
            Err(Error::Io(std::io::Error::last_os_error()))
        }
    }
}

/// 非 unix 目标没有进程组语义：configure 什么都不做，terminate 返回
/// [Error::Unsupported]，[kill] 随即降级为 Child::kill。
#[cfg(not(unix))]
mod process_group {
    use super::*;

    pub(crate) fn configure(_cmd: &mut Command) {}

    pub(crate) fn terminate(_child: &mut Child) -> Result<()> {
        Err(Error::Unsupported("non-unix targets have no process groups; kill falls back to Child::kill"))
    }
}

// ---------------------------------------------------------------------------
// PTY 后端
// ---------------------------------------------------------------------------
//
// 真 PTY 依赖 libc（可选依赖，只有 platform-native 会打开），所以整块实现只在
// unix + platform-native 下编译。其余组合（unix 未开 feature、Windows）拿到同
// 名同签名的空实现，一律返回 [Error::Unsupported]：用管道冒充终端会让 isatty /
// 行缓冲 / SIGWINCH 全部撒谎。
//
// 本文件里的平台专属符号只允许出现在下面这两个模块内，模块外一个字都没有
// —— 这是 platform-audit.py 要求的不变量。

#[cfg(unix)]
mod pty {
    #[cfg(feature = "platform-native")]
    mod imp {
        use std::fs::File;
        use std::os::unix::io::{AsRawFd, FromRawFd, RawFd};

        use super::super::*;

        // ---- 真 PTY：起进程（三个 stdio 都接到 slave，master 非阻塞搬运）----

        /// PTY 模式（unix）：真 PTY 起进程，master 由后台线程非阻塞搬运。
        ///
        /// 与管道模式的三处关键差别：
        ///
        /// 1. **不做 process_group(0)**。子进程在 exec 前自己 setsid()，而 setsid() 对
        ///    「已经是进程组组长」的进程会 EPERM —— 先让父侧把它设成组长就正好踩这个坑。
        ///    setsid 之后 pgid == pid，process_group::terminate 的 kill(-pid) 依然成立。
        /// 2. **stderr 不单独分流**：三个 stdio 全是 slave，内核在 master 上把 stdout 与
        ///    stderr 合流，所以只起一个 reader，字节全进 stdout 缓冲。
        /// 3. **stdin 内容写进 master**，就像人在终端里敲字；不附加 EOF（见模块文档第 7 条）。
        pub(crate) fn start(mut cmd: Command, req: ExecRequest) -> Result<ExecHandle> {
            use std::os::unix::process::CommandExt;

            let program = cmd.get_program().to_string_lossy().into_owned();
            let started_at = SystemTime::now();
            let start_instant = Instant::now();
            let stdin_payload = req.stdin.clone();

            let (master, slave) = open_pty_pair()?;
            let master_fd = master.as_raw_fd();
            apply_winsize(master_fd, DEFAULT_PTY_ROWS, DEFAULT_PTY_COLS)?;

            for (key, value) in &req.env {
                cmd.env(key, value);
            }

            // 三个 stdio 都指向同一个 slave 终端实例。用 try_clone（dup）而不是重复 open：
            // 重复 open 会拿到三个「不同的」终端实例语义，控制终端判定会变得很脆。
            let slave_out = slave.try_clone().map_err(Error::Io)?;
            let slave_err = slave.try_clone().map_err(Error::Io)?;
            cmd.stdin(Stdio::from(slave))
                .stdout(Stdio::from(slave_out))
                .stderr(Stdio::from(slave_err));

            // SAFETY: 闭包里只调用 async-signal-safe 的 setsid(2) 与 ioctl(2)，不分配内存、
            // 不碰 Rust 运行时状态 —— fork 与 exec 之间只允许这类动作。
            unsafe {
                cmd.pre_exec(|| {
                    if libc::setsid() < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    // std 在跑 pre_exec 之前已经把 slave dup2 到 0/1/2，所以对 fd 0 调
                    // TIOCSCTTY 就等价于 login_tty()：把 slave 立为控制终端。
                    if libc::ioctl(libc::STDIN_FILENO, libc::TIOCSCTTY as _, 0) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }

            let mut child = cmd.spawn().map_err(|source| Error::Spawn { program, source })?;

            let max_bytes = req.max_output_bytes;
            let stdout_buf = Arc::new(Mutex::new(OutputBuffer::new(max_bytes)));
            let stderr_buf = Arc::new(Mutex::new(OutputBuffer::new(max_bytes)));

            // try_clone 失败（EMFILE 之类）也走 bind_thread：那种情况下子进程已经在跑，
            // 必须收掉，否则句柄拿到 Err 却留下一棵孤儿进程树。
            let mut threads: Vec<ThreadSlot> = Vec::with_capacity(2);
            let reader = master
                .try_clone()
                .map_err(Error::Io)
                .and_then(|m| spawn_pty_reader(m, Arc::clone(&stdout_buf)));
            threads.push(bind_thread(&mut child, reader)?);

            if let Some(payload) = stdin_payload {
                let writer = master
                    .try_clone()
                    .map_err(Error::Io)
                    .and_then(|m| spawn_pty_stdin_writer(payload, m));
                threads.push(bind_thread(&mut child, writer)?);
            }

            Ok(ExecHandle {
                id: next_id(),
                child,
                started_at,
                ended_at: None,
                start_instant,
                ran_for: None,
                timeout_ms: req.timeout_ms,
                background: req.background,
                pty: true,
                pty_master: Some(master),
                stdout_buf,
                stderr_buf,
                threads,
                status: None,
            })
        }

        /// 改窗口大小：ExecHandle::resize 的统一入口。
        ///
        /// master = None 说明这个句柄走的是管道（管道没有窗口概念），报错而不是
        /// 静默成功。
        pub(crate) fn resize(master: Option<&File>, rows: u16, cols: u16) -> Result<()> {
            let master = master.ok_or(Error::Unsupported(
                "resize (this handle is not a PTY; a pipe has no window size)",
            ))?;
            apply_winsize(master.as_raw_fd(), rows, cols)
        }

        // ---- 真 PTY：底层设施（打开 pty、fcntl、ioctl、读线程、写线程）----

        /// PTY 未显式指定窗口大小时用的初始值：24 行 × 80 列，即经典终端尺寸。
        ///
        /// 必须给个非零值：0x0 会让一堆 TUI 在启动时算出负数布局然后 panic 或画歪。
        const DEFAULT_PTY_ROWS: u16 = 24;
        /// 见 [DEFAULT_PTY_ROWS]。80 列的来历见 Cargo 之外的常识：VT100 以来的默认值。
        const DEFAULT_PTY_COLS: u16 = 80;

        /// 读线程等 master 可读时，poll(2) 单次最长阻塞。
        ///
        /// 50ms 是「子进程退出后 [DRAIN_GRACE]（250ms）之内一定来得及收尾」与「空转不
        /// 烧 CPU」之间的折中：poll 返回 0 就再等一轮，不做任何 read，因此空闲的 PTY
        /// 每秒只有 20 次唤醒。
        const PTY_POLL_TIMEOUT_MS: i32 = 50;

        /// 把 errno 包成带 syscall 名字的 IO 错误，避免调用方只看到一个光秃秃的 EIO。
        fn pty_io(what: &'static str) -> Error {
            let source = std::io::Error::last_os_error();
            Error::Io(std::io::Error::new(
                source.kind(),
                format!("pty {what} failed: {source}"),
            ))
        }

        /// 打开一对（master, slave）。
        ///
        /// 走 posix_openpt 而不是 openpty(3)：后者在 glibc < 2.34 上位于 libutil，只链
        /// libc 会链接失败；posix_openpt / grantpt / unlockpt / ptsname 全在 libc 里，
        /// macOS 与 Linux 都能直接用。
        fn open_pty_pair() -> Result<(File, File)> {
            use std::ffi::CString;

            // O_NOCTTY：master 不该成为「本进程」的控制终端，我们只需要读写它。
            let master_fd = unsafe { libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY) };
            if master_fd < 0 {
                return Err(pty_io("posix_openpt"));
            }
            // 先接管 fd：后面任何一步失败都由 File::drop 关掉它，不会泄漏描述符。
            let master = unsafe { File::from_raw_fd(master_fd) };
            set_cloexec(master_fd)?;

            // grantpt/unlockpt 失败说明这个 PTY 拿不到（权限或内核资源问题）。这里必须
            // 报错而不是继续去 open 一个打不开的 slave 路径。
            if unsafe { libc::grantpt(master_fd) } != 0 {
                return Err(pty_io("grantpt"));
            }
            if unsafe { libc::unlockpt(master_fd) } != 0 {
                return Err(pty_io("unlockpt"));
            }

            let name = slave_name(master_fd)?;
            let c_name = CString::new(name)
                .map_err(|_| Error::Unsupported("NUL byte in the slave pty path"))?;
            let slave_fd = unsafe { libc::open(c_name.as_ptr(), libc::O_RDWR | libc::O_NOCTTY) };
            if slave_fd < 0 {
                return Err(pty_io("open(slave)"));
            }
            let slave = unsafe { File::from_raw_fd(slave_fd) };

            // master 必须非阻塞：这是「poll 不阻塞、read 也绝不阻塞」的前提。
            set_nonblocking(master_fd)?;
            Ok((master, slave))
        }

        /// 取 slave 的 /dev 路径。
        ///
        /// ptsname(3) 返回的是库内静态缓冲，POSIX 并不保证线程安全；用一个进程级锁把它
        /// 串起来，取完立刻拷成 String。Linux 上有 ptsname_r，但它不在 POSIX 里，macOS
        /// 的可用性也随版本变，统一走锁 + 拷贝更省事。
        fn slave_name(master_fd: RawFd) -> Result<String> {
            static NAME_LOCK: Mutex<()> = Mutex::new(());
            let _guard = NAME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let ptr = unsafe { libc::ptsname(master_fd) };
            if ptr.is_null() {
                return Err(pty_io("ptsname"));
            }
            let name = unsafe { std::ffi::CStr::from_ptr(ptr) };
            name.to_str()
                .map(str::to_string)
                .map_err(|_| Error::Unsupported("slave pty path is not valid UTF-8"))
        }

        /// 标记 fd 为 exec 时关闭。
        ///
        /// posix_openpt 回来的 fd 默认**不**带 CLOEXEC。不处理的话 master 会被子进程继承：
        /// 句柄泄漏是小事，真正的问题是它让「谁会关掉最后一个 slave」变得难以推理。
        fn set_cloexec(fd: RawFd) -> Result<()> {
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
            if flags < 0 {
                return Err(pty_io("fcntl(F_GETFD)"));
            }
            if unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } < 0 {
                return Err(pty_io("fcntl(F_SETFD, FD_CLOEXEC)"));
            }
            Ok(())
        }

        /// 给 fd 打开 O_NONBLOCK。
        fn set_nonblocking(fd: RawFd) -> Result<()> {
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
            if flags < 0 {
                return Err(pty_io("fcntl(F_GETFL)"));
            }
            if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
                return Err(pty_io("fcntl(F_SETFL, O_NONBLOCK)"));
            }
            Ok(())
        }

        /// 用 ioctl(TIOCSWINSZ) 设窗口大小。rows/cols 原样下发，不做钳制。
        fn apply_winsize(fd: RawFd, rows: u16, cols: u16) -> Result<()> {
            let size = libc::winsize {
                ws_row: rows,
                ws_col: cols,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            // 第三个参数按指针传：内核只读这个结构，不做回写。
            let rc = unsafe { libc::ioctl(fd, libc::TIOCSWINSZ as _, &size as *const libc::winsize) };
            if rc == 0 {
                Ok(())
            } else {
                Err(pty_io("ioctl(TIOCSWINSZ)"))
            }
        }

        /// PTY 的读线程：poll(2) 等可读 → 非阻塞 read → 进有界缓冲，直到 EOF。
        ///
        /// 为什么 poll + 非阻塞 read 而不是「阻塞 read」：阻塞 read 会在子进程静默时把
        /// 线程钉死在内核里，无法在 [ExecHandle] 收尾时判断「是不是该退出了」；非阻塞
        /// read 单用又要忙等。两件结合起来既不忙等，也能在 slave 全关时干净退出。
        fn spawn_pty_reader(mut master: File, sink: Arc<Mutex<OutputBuffer>>) -> Result<ThreadSlot> {
            let done = Arc::new(AtomicBool::new(false));
            let flag = Arc::clone(&done);
            let handle = thread::Builder::new()
                .name("unified_exec-pty".to_string())
                .spawn(move || {
                    let fd = master.as_raw_fd();
                    let mut chunk = [0u8; 8192];
                    loop {
                        let mut pfd = libc::pollfd {
                            fd,
                            events: libc::POLLIN,
                            revents: 0,
                        };
                        let rc = unsafe { libc::poll(&mut pfd, 1, PTY_POLL_TIMEOUT_MS) };
                        if rc < 0 {
                            if std::io::Error::last_os_error().kind()
                                == std::io::ErrorKind::Interrupted
                            {
                                continue;
                            }
                            break;
                        }
                        if rc == 0 {
                            // 超时：既没数据也没挂断。交互式 shell 静默几分钟是常态，
                            // 这里继续等，不做任何记账。
                            continue;
                        }
                        let hung_up = pfd.revents & libc::POLLHUP != 0;
                        // POLLHUP / POLLERR 也要再读一遍：master 上常常还压着最后几个字节，
                        // 读空之后 read 才给出 0（macOS）或 EIO（Linux）。
                        match master.read(&mut chunk) {
                            Ok(0) => break,
                            Ok(n) => lock(&sink).push(&chunk[..n]),
                            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                            // 非阻塞 + 已挂断 = 真的没东西了；不加这个判断会在 POLLHUP
                            // 常驻时原地空转。
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                                if hung_up {
                                    break;
                                }
                                continue;
                            }
                            // 其余错误（Linux 上 slave 全关是 EIO）当作流结束。
                            Err(_) => break,
                        }
                    }
                    flag.store(true, Ordering::Release);
                })
                .map_err(|source| Error::Thread { what: "pty-master", source })?;
            Ok(ThreadSlot { done, handle: Some(handle) })
        }

        /// 把 req.stdin 的内容写进 master，等价于「人把这几行敲进终端」。
        ///
        /// 三条与管道模式不同的规矩：
        ///
        /// - master 是非阻塞的，写满（子进程不读）会得到 EAGAIN，所以这里轮询重试，
        ///   而不是像管道那样一次 write_all 了事。
        /// - **不额外发 EOF**：EOF 在终端上没有「关一半」的表达，关掉 master 等于挂断整个
        ///   会话；要结束交互式程序，请在 payload 里自己写 exit / Ctrl-D 对应的自结命令。
        /// - 有 5 秒硬上限：子进程可能永远不读 stdin，线程不能因此悬着。
        fn spawn_pty_stdin_writer(payload: String, mut master: File) -> Result<ThreadSlot> {
            const WRITE_BUDGET: Duration = Duration::from_secs(5);
            let done = Arc::new(AtomicBool::new(false));
            let flag = Arc::clone(&done);
            let handle = thread::Builder::new()
                .name("unified_exec-pty-stdin".to_string())
                .spawn(move || {
                    let deadline = Instant::now() + WRITE_BUDGET;
                    let mut rest = payload.as_bytes();
                    while !rest.is_empty() {
                        match master.write(rest) {
                            Ok(0) => break,
                            Ok(n) => rest = &rest[n..],
                            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                                if Instant::now() >= deadline {
                                    break;
                                }
                                thread::sleep(Duration::from_millis(2));
                            }
                            // 子进程已退出或终端被挂断：正常收敛，不往上抛。
                            Err(_) => break,
                        }
                    }
                    let _ = master.flush();
                    flag.store(true, Ordering::Release);
                })
                .map_err(|source| Error::Thread { what: "pty-stdin", source })?;
            Ok(ThreadSlot { done, handle: Some(handle) })
        }
    }

    /// unix 但没开 platform-native：libc 与 PTY API 都没编进来，保持同名同签名，
    /// 一律 [Error::Unsupported]。
    #[cfg(not(feature = "platform-native"))]
    mod imp {
        use super::super::*;

        pub(crate) fn start(_cmd: Command, _req: ExecRequest) -> Result<ExecHandle> {
            Err(Error::Unsupported("PTY requires platform-native on unix"))
        }

        pub(crate) fn resize(
            _master: Option<&std::fs::File>,
            _rows: u16,
            _cols: u16,
        ) -> Result<()> {
            Err(Error::Unsupported("PTY requires platform-native on unix"))
        }
    }

    pub(crate) use imp::*;
}

/// 非 unix：没有 PTY 后端（Windows 需要 ConPTY 那一套句柄与线程模型），老实返回
/// [Error::Unsupported]，不拿管道冒充终端。
#[cfg(not(unix))]
mod pty {
    use super::*;

    pub(crate) fn start(_cmd: Command, _req: ExecRequest) -> Result<ExecHandle> {
        Err(Error::Unsupported("PTY requires platform-native on unix"))
    }

    pub(crate) fn resize(
        _master: Option<&std::fs::File>,
        _rows: u16,
        _cols: u16,
    ) -> Result<()> {
        Err(Error::Unsupported("PTY requires platform-native on unix"))
    }
}

// ---------------------------------------------------------------------------
// 小工具
// ---------------------------------------------------------------------------

/// 锁一个缓冲区，容忍中毒（读线程 panic 不该让整个句柄不可用；缓冲本身仍是自洽的）。
fn lock(buffer: &Arc<Mutex<OutputBuffer>>) -> std::sync::MutexGuard<'_, OutputBuffer> {
    buffer.lock().unwrap_or_else(|e| e.into_inner())
}

/// cwd 必须在启动前就确认可用，否则 spawn 只会给一个不带路径的 NotFound。
fn ensure_dir(dir: &Path) -> Result<()> {
    let meta = std::fs::metadata(dir).map_err(|source| Error::Cwd {
        path: dir.display().to_string(),
        source,
    })?;
    if !meta.is_dir() {
        return Err(Error::Cwd {
            path: dir.display().to_string(),
            source: std::io::Error::other("this path is not a directory"),
        });
    }
    Ok(())
}

/// 生成句柄 id：exec-本进程pid-自增序号。不引 uuid，够用且易读。
fn next_id() -> String {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed) + 1;
    format!("exec-{}-{n}", std::process::id())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试默认请求：10 秒超时、8 KiB 输出上限、无 pty、前台。
    fn spec(program: &str, args: &[&str]) -> ExecRequest {
        ExecRequest {
            program: program.to_string(),
            args: args.iter().map(|a| (*a).to_string()).collect(),
            timeout_ms: 10_000,
            max_output_bytes: 8 * 1024,
            ..ExecRequest::default()
        }
    }

    /// 轮询到非 Running，或者到时限为止。
    fn poll_until_done(handle: &mut ExecHandle, limit: Duration) -> Poll {
        let deadline = Instant::now() + limit;
        loop {
            let seen = poll(handle).expect("poll 在正常子进程上不应失败");
            if !matches!(seen, Poll::Running) {
                return seen;
            }
            if Instant::now() >= deadline {
                return Poll::Running;
            }
            thread::sleep(Duration::from_millis(2));
        }
    }

    // -- 纯逻辑：截断 ------------------------------------------------------

    #[test]
    fn truncate_keeps_short_output_intact() {
        let out = truncate_output(b"hello", 16);
        assert_eq!(out.text, "hello");
        assert_eq!(out.omitted_bytes, 0);
        assert_eq!(out.kept_bytes, 5);
        assert!(!out.is_truncated());
    }

    #[test]
    fn truncate_keeps_head_and_tail_with_omitted_count() {
        let body: Vec<u8> = (0..100u8).map(|i| b'a' + (i % 26)).collect();
        let out = truncate_output(&body, 20);

        assert_eq!(out.omitted_bytes, 100 - 20);
        assert_eq!(out.kept_bytes, 20);
        assert!(out.is_truncated());
        // 头 10 字节与尾 10 字节必须原样保留。
        let head = String::from_utf8(body[..10].to_vec()).expect("ascii 头");
        let tail = String::from_utf8(body[90..].to_vec()).expect("ascii 尾");
        assert!(out.text.starts_with(&head), "头被破坏: {:?}", out.text);
        assert!(out.text.ends_with(&tail), "尾被破坏: {:?}", out.text);
        assert!(out.text.contains("80 bytes omitted"), "标记必须写清省略量: {:?}", out.text);
    }
    /// v3.0.6 (P1): the head stops at an arbitrary BYTE (half the budget), so a
    /// multi-byte character can straddle head/tail. Decoding the halves
    /// separately turned that one character into replacement glyphs.
    #[test]
    fn a_character_split_at_the_head_boundary_is_not_mangled() {
        let mut buf = OutputBuffer::new(32 * 1024);
        // head_cap is 16 KiB; stop one byte short so 1 byte of "中" lands in
        // the head and the other 2 in the tail.
        let mut body = vec![b'a'; 16 * 1024 - 1];
        body.extend_from_slice("中".as_bytes());
        let len = body.len();
        buf.push(&body);
        let out = buf.rendered();
        assert_eq!(out.omitted_bytes, 0, "nothing was dropped");
        assert!(
            !out.text.contains('\u{FFFD}'),
            "a character split across the buffer boundary must not become U+FFFD: {:?}",
            &out.text[out.text.len().saturating_sub(12)..]
        );
        assert!(out.text.ends_with('中'), "the character must survive whole");
        assert_eq!(out.text.len(), len);
    }

    #[test]
    fn truncate_does_not_split_utf8_characters() {
        // 8 个三字节字符，共 24 字节；切点必然落在字符中间。
        let body = "世界世界世界世界".as_bytes();
        let out = truncate_output(body, 8);

        assert!(!out.text.contains('\u{FFFD}'), "不能出现替换字符: {:?}", out.text);
        assert!(out.text.starts_with('世'), "头应从完整字符开始: {:?}", out.text);
        assert!(out.text.ends_with('界'), "尾应落在完整字符边界: {:?}", out.text);
        assert!(out.omitted_bytes > 0);
    }

    #[test]
    fn truncate_with_zero_budget_reports_everything_omitted() {
        let out = truncate_output(b"abcdef", 0);
        assert_eq!(out.kept_bytes, 0);
        assert_eq!(out.omitted_bytes, 6);
        assert!(out.text.contains("6 bytes omitted"));
    }

    #[test]
    fn truncate_at_exact_boundary_is_not_truncated() {
        let out = truncate_output(b"12345678", 8);
        assert_eq!(out.text, "12345678");
        assert_eq!(out.omitted_bytes, 0);
        assert!(!out.text.contains("omitted"));
    }

    // -- 纯逻辑：超时 ------------------------------------------------------

    #[test]
    fn has_timed_out_treats_zero_as_unlimited() {
        assert!(!has_timed_out(Duration::from_secs(3600), 0));
        assert_eq!(timeout_remaining(Duration::from_secs(3600), 0), None);
    }

    #[test]
    fn timeout_arithmetic_boundaries() {
        assert!(!has_timed_out(Duration::from_millis(99), 100));
        assert!(has_timed_out(Duration::from_millis(100), 100));
        assert_eq!(
            timeout_remaining(Duration::from_millis(40), 100),
            Some(Duration::from_millis(60))
        );
        assert_eq!(timeout_remaining(Duration::from_millis(140), 100), None);
        // 两个纯函数必须自洽。
        assert_eq!(
            has_timed_out(Duration::from_millis(140), 100),
            timeout_remaining(Duration::from_millis(140), 100).is_none()
        );
    }

    // -- 真实进程 ----------------------------------------------------------

    #[test]
    fn echo_stdout_is_captured_and_exit_zero() {
        let mut handle = start(spec("echo", &["hello-close"])).expect("echo 应当能启动");
        let seen = poll_until_done(&mut handle, Duration::from_secs(5));
        assert!(matches!(seen, Poll::Exited { code: Some(0) }), "实际: {seen:?}");
        assert!(handle.stdout().text.contains("hello-close"));
        assert_eq!(handle.stderr().text, "");
        assert!(handle.duration() > Duration::ZERO);
        assert!(handle.ended_at.is_some());
    }

    #[test]
    fn non_zero_exit_code_is_reported() {
        let mut handle = start(spec("sh", &["-c", "exit 3"])).expect("sh 应当能启动");
        let seen = poll_until_done(&mut handle, Duration::from_secs(5));
        assert_eq!(seen.exit_code(), Some(3), "实际: {seen:?}");
        assert!(seen.is_exited());
    }

    #[test]
    fn stderr_is_captured_separately() {
        let mut handle = start(spec("sh", &["-c", "printf err-text >&2"])).expect("sh 应当能启动");
        let _ = poll_until_done(&mut handle, Duration::from_secs(5));
        assert!(
            handle.stderr().text.contains("err-text"),
            "stderr: {:?}",
            handle.stderr().text
        );
        assert_eq!(handle.stdout().text, "");
        assert_eq!(handle.captured_stdout_bytes(), 0);
        assert!(handle.captured_stderr_bytes() > 0);
    }

    #[test]
    fn sleep_past_timeout_reports_timed_out() {
        let mut request = spec("sleep", &["5"]);
        request.timeout_ms = 150;
        let mut handle = start(request).expect("sleep 应当能启动");

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut timed_out = false;
        while Instant::now() < deadline {
            match poll(&mut handle).expect("poll") {
                Poll::TimedOut => {
                    timed_out = true;
                    break;
                }
                Poll::Running => thread::sleep(Duration::from_millis(5)),
                Poll::Exited { code } => panic!("sleep 5 不该在 150ms 内退出: {code:?}"),
            }
        }
        assert!(timed_out, "150ms 之后必须报 TimedOut");
        assert!(handle.ended_at.is_none(), "TimedOut 不是终态，不应记退出时间");

        kill(&mut handle).expect("kill 应当成功");
        match poll(&mut handle).expect("kill 后 poll") {
            Poll::Exited { code } => assert_ne!(code, Some(0), "被 SIGKILL 的进程不应报 0"),
            other => panic!("kill 后应为 Exited，实际 {other:?}"),
        }
    }

    #[test]
    fn kill_preserves_output_produced_before_it() {
        // 用 /bin/echo（外部程序，write 不经过 shell 的 stdio 缓冲），确保这行
        // 在 kill 之前确实已经进了管道。
        let mut handle =
            start(spec("sh", &["-c", "/bin/echo before-sleep; sleep 5"])).expect("sh 应当能启动");
        thread::sleep(Duration::from_millis(150));
        kill(&mut handle).expect("kill 应当成功");

        match poll(&mut handle).expect("poll") {
            Poll::Exited { code } => assert_ne!(code, Some(0)),
            other => panic!("kill 后应为 Exited，实际 {other:?}"),
        }
        assert!(
            handle.stdout().text.contains("before-sleep"),
            "kill 前已产生的输出必须保留，实际: {:?}",
            handle.stdout().text
        );
    }

    #[test]
    fn kill_after_exit_is_a_noop() {
        let mut handle = start(spec("echo", &["done"])).expect("echo 应当能启动");
        let _ = poll_until_done(&mut handle, Duration::from_secs(5));
        // 已经退出：kill 必须幂等且不丢输出。
        kill(&mut handle).expect("对已退出的句柄 kill 应当是空操作");
        assert!(handle.stdout().text.contains("done"));
        assert!(matches!(poll(&mut handle).expect("poll"), Poll::Exited { code: Some(0) }));
    }

    #[test]
    fn large_output_is_truncated_with_marker() {
        let mut request = spec(
            "sh",
            &[
                "-c",
                "i=0; while [ $i -lt 3000 ]; do echo \"line $i pppppppppppppppppppp\"; i=$((i+1)); done",
            ],
        );
        request.max_output_bytes = 1024;
        let mut handle = start(request).expect("sh 应当能启动");
        let seen = poll_until_done(&mut handle, Duration::from_secs(20));
        assert_eq!(seen.exit_code(), Some(0), "实际: {seen:?}");

        let out = handle.stdout();
        assert!(handle.captured_stdout_bytes() > 1024, "总量应远超上限");
        assert!(out.is_truncated(), "必须标记截断");
        assert!(out.kept_bytes <= 1024, "保留量不能超过上限: {}", out.kept_bytes);
        assert!(out.text.contains("line 0 "), "头部必须保留首行");
        assert!(out.text.contains("line 2999"), "尾部必须保留末行");
        assert!(out.text.contains("omitted"), "必须有省略标记");
    }

    #[test]
    fn unicode_output_survives_round_trip() {
        let mut handle = start(spec("echo", &["héllo 世界 ✓"])).expect("echo 应当能启动");
        let _ = poll_until_done(&mut handle, Duration::from_secs(5));
        let text = handle.stdout().text;
        assert!(text.contains("héllo 世界 ✓"), "实际: {text:?}");
        assert!(!text.contains('\u{FFFD}'));
    }

    #[test]
    fn empty_program_is_rejected() {
        assert!(matches!(start(spec("", &[])), Err(Error::EmptyProgram)));
    }

    #[test]
    fn whitespace_program_is_rejected() {
        assert!(matches!(start(spec("   ", &[])), Err(Error::EmptyProgram)));
    }

    #[test]
    fn missing_cwd_is_rejected() {
        let mut request = spec("echo", &["x"]);
        request.cwd = Some(PathBuf::from("/tmp/close-unified-exec-missing-dir-9f3a"));
        assert!(matches!(start(request), Err(Error::Cwd { .. })));
    }

    #[test]
    fn missing_program_is_a_spawn_error() {
        match start(spec("close-no-such-binary-xyz", &[])) {
            Err(Error::Spawn { program, source }) => {
                assert_eq!(program, "close-no-such-binary-xyz");
                assert_eq!(source.kind(), std::io::ErrorKind::NotFound);
            }
            other => panic!("应当是 Spawn 错误，实际: {other:?}"),
        }
    }

    #[test]
    fn env_is_passed_to_the_child() {
        let mut request = spec("sh", &["-c", "printf %s \"$CLOSE_UNIFIED_EXEC_PROBE\""]);
        request.env =
            vec![("CLOSE_UNIFIED_EXEC_PROBE".to_string(), "probe-value".to_string())];
        let mut handle = start(request).expect("sh 应当能启动");
        let _ = poll_until_done(&mut handle, Duration::from_secs(5));
        assert!(
            handle.stdout().text.contains("probe-value"),
            "stdout: {:?}",
            handle.stdout().text
        );
    }

    #[test]
    fn stdin_is_written_to_the_child() {
        let mut request = spec("sh", &["-c", "cat"]);
        request.stdin = Some("ping-pong\n".to_string());
        let mut handle = start(request).expect("sh 应当能启动");
        let seen = poll_until_done(&mut handle, Duration::from_secs(5));
        assert_eq!(seen.exit_code(), Some(0), "stdin 关闭后 cat 应当正常退出");
        assert!(
            handle.stdout().text.contains("ping-pong"),
            "stdout: {:?}",
            handle.stdout().text
        );
    }

    #[cfg(unix)]
    #[test]
    fn cwd_is_honoured() {
        let dir = tempfile::Builder::new()
            .prefix("close-unified-exec-cwd-")
            .tempdir_in("/tmp")
            .expect("在 /tmp 下建临时目录");
        let mut request = spec("sh", &["-c", "pwd -P"]);
        request.cwd = Some(dir.path().to_path_buf());

        let mut handle = start(request).expect("sh 应当能启动");
        let _ = poll_until_done(&mut handle, Duration::from_secs(5));

        let expected = std::fs::canonicalize(dir.path()).expect("canonicalize 临时目录");
        let printed = handle.stdout().text.trim().to_string();
        assert_eq!(
            Path::new(&printed),
            expected.as_path(),
            "pwd 应当落在指定 cwd，实际: {printed:?}"
        );
    }

    #[test]
    fn background_execution_ignores_the_deadline() {
        let mut request = spec("sleep", &["5"]);
        request.timeout_ms = 50;
        request.background = true;
        let mut handle = start(request).expect("sleep 应当能启动");

        thread::sleep(Duration::from_millis(200));
        assert!(
            matches!(poll(&mut handle).expect("poll"), Poll::Running),
            "background 执行不应因为越过 deadline 报 TimedOut"
        );

        kill(&mut handle).expect("kill 应当成功");
    }

    #[test]
    fn three_concurrent_processes_finish_independently() {
        let mut handles: Vec<ExecHandle> = Vec::new();
        for i in 0..3u32 {
            let token = format!("worker-{i}");
            let request = spec("echo", &[token.as_str()]);
            handles.push(start(request).expect("并发启动应当成功"));
        }

        for (i, mut handle) in handles.into_iter().enumerate() {
            let seen = poll_until_done(&mut handle, Duration::from_secs(10));
            assert_eq!(seen.exit_code(), Some(0), "第 {i} 个进程: {seen:?}");
            let expected = format!("worker-{i}");
            assert!(
                handle.stdout().text.contains(&expected),
                "第 {i} 个进程的输出串了: {:?}",
                handle.stdout().text
            );
        }
    }

    // -- PTY（unix 走真 PTY；非 unix 必须是 Unsupported）--------------------

    /// 在默认请求上打开 pty：其余字段（10 秒超时、8 KiB 上限、前台）保持不变。
    fn pty_spec(program: &str, args: &[&str]) -> ExecRequest {
        ExecRequest { pty: true, ..spec(program, args) }
    }

    /// 用 ps 判断进程是否还活着。僵尸（stat 以 Z 开头）算已死 —— 被 SIGKILL 之后
    /// 进程会短暂以 zombie 存在，直到父进程 reap；那不是「残留」。
    #[cfg(all(feature = "platform-native", unix))]
    fn process_is_running(pid: u32) -> bool {
        let out = std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
            .expect("ps 应当可用");
        let stat = String::from_utf8_lossy(&out.stdout).trim().to_string();
        !stat.is_empty() && !stat.starts_with('Z')
    }

    /// 等到 pid 文件里出现一个可解析的 pid，返回它；超时返回 None。
    #[cfg(all(feature = "platform-native", unix))]
    fn read_pid_file(path: &Path, limit: Duration) -> Option<u32> {
        let deadline = Instant::now() + limit;
        while Instant::now() < deadline {
            if let Ok(text) = std::fs::read_to_string(path) {
                if let Ok(pid) = text.trim().parse::<u32>() {
                    return Some(pid);
                }
            }
            thread::sleep(Duration::from_millis(10));
        }
        None
    }

    #[cfg(all(feature = "platform-native", unix))]
    #[test]
    fn pty_echo_runs_and_captures_output() {
        let mut handle = start(pty_spec("sh", &["-c", "echo hello"])).expect("PTY 应当能启动");
        assert!(handle.pty, "句柄必须记住这是 PTY");
        let seen = poll_until_done(&mut handle, Duration::from_secs(5));
        assert_eq!(seen.exit_code(), Some(0), "实际: {seen:?}");
        assert!(
            handle.stdout().text.contains("hello"),
            "stdout: {:?}",
            handle.stdout().text
        );
    }

    #[cfg(all(feature = "platform-native", unix))]
    #[test]
    fn pty_children_see_a_real_tty() {
        // test -t 是 isatty(3)。管道模式这条永远失败，所以它同时证明「没有撒谎」。
        let mut handle = start(pty_spec("sh", &["-c", "test -t 0 && test -t 1 && echo tty-ok"]))
            .expect("PTY 应当能启动");
        let seen = poll_until_done(&mut handle, Duration::from_secs(5));
        assert_eq!(
            seen.exit_code(),
            Some(0),
            "isatty 判定为假，说明 stdio 没接到 slave: {:?}",
            handle.stdout().text
        );
        assert!(handle.stdout().text.contains("tty-ok"));
    }

    #[cfg(all(feature = "platform-native", unix))]
    #[test]
    fn pty_has_a_controlling_terminal_and_default_window_size() {
        // tty 打印控制终端路径；stty size 从终端读行/列。
        let mut handle = start(pty_spec("sh", &["-c", "tty; stty size"])).expect("PTY 应当能启动");
        let _ = poll_until_done(&mut handle, Duration::from_secs(5));
        let text = handle.stdout().text.clone();
        assert!(text.contains("/dev/tty"), "拿不到控制终端: {text:?}");
        assert!(text.contains("24 80"), "默认窗口应为 24x80，实际: {text:?}");
    }

    #[cfg(all(feature = "platform-native", unix))]
    #[test]
    fn pty_interactive_shell_reads_stdin_and_exits_on_exit() {
        // 输出必须与回显不同：终端 echo 会把输入原样打回来，只有真的执行了
        // printf 才会出现 "pty-ran"。
        let mut request = pty_spec("sh", &[]);
        request.stdin = Some("printf 'pty-ran %s\\n' ok\nexit\n".to_string());
        let mut handle = start(request).expect("交互式 sh 应当能启动");

        let seen = poll_until_done(&mut handle, Duration::from_secs(10));
        assert!(seen.is_exited(), "输入 exit 之后必须结束，实际: {seen:?}");
        assert_eq!(seen.exit_code(), Some(0), "exit 应当返回 0");
        assert!(
            handle.stdout().text.contains("pty-ran ok"),
            "stdin 没送到子进程: {:?}",
            handle.stdout().text
        );
    }

    #[cfg(all(feature = "platform-native", unix))]
    #[test]
    fn pty_resize_updates_the_window_size() {
        let mut handle =
            start(pty_spec("sh", &["-c", "sleep 0.4; stty size"])).expect("PTY 应当能启动");
        handle.resize(30, 100).expect("resize 应当成功");
        let seen = poll_until_done(&mut handle, Duration::from_secs(5));
        assert_eq!(seen.exit_code(), Some(0), "实际: {seen:?}");
        assert!(
            handle.stdout().text.contains("30 100"),
            "resize 没生效: {:?}",
            handle.stdout().text
        );
        // 0x0 是内核允许的边界值：不能 panic，也不该被静默拒绝。
        assert!(
            handle.resize(0, 0).is_ok(),
            "0 行 0 列必须原样下发而不是报错"
        );
    }

    #[cfg(all(feature = "platform-native", unix))]
    #[test]
    fn pty_timeout_reports_timed_out_then_kill_ends_it() {
        let mut request = pty_spec("sh", &["-c", "sleep 5"]);
        request.timeout_ms = 200;
        let mut handle = start(request).expect("PTY 应当能启动");

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut timed_out = false;
        while Instant::now() < deadline {
            match poll(&mut handle).expect("poll") {
                Poll::TimedOut => {
                    timed_out = true;
                    break;
                }
                Poll::Running => thread::sleep(Duration::from_millis(5)),
                Poll::Exited { code } => panic!("sleep 5 不该在 200ms 内退出: {code:?}"),
            }
        }
        assert!(timed_out, "越过 deadline 之后必须报 TimedOut");
        assert!(handle.ended_at.is_none(), "TimedOut 不是终态");

        kill(&mut handle).expect("kill 应当成功");
        let seen = poll(&mut handle).expect("kill 后 poll");
        assert!(seen.is_exited(), "kill 之后应当是终态: {seen:?}");
        assert_ne!(seen.exit_code(), Some(0), "被 SIGKILL 的进程不该报 0");
    }

    #[cfg(all(feature = "platform-native", unix))]
    #[test]
    fn pty_kill_takes_down_the_whole_process_group() {
        let dir = tempfile::Builder::new()
            .prefix("close-unified-exec-pty-pg-")
            .tempdir_in("/tmp")
            .expect("在 /tmp 下建临时目录");
        let pidfile = dir.path().join("grandchild.pid");
        // 非交互 sh 不开 job control，所以后台 sleep 与 sh 同组；sh 自己 setsid 之后
        // 组 id == sh 的 pid，于是 kill(-pid) 必须连它一起收掉。
        let script = format!("sleep 30 & echo $! > {}; wait", pidfile.display());
        let mut handle = start(pty_spec("sh", &["-c", &script])).expect("PTY 应当能启动");

        let grandchild = read_pid_file(&pidfile, Duration::from_secs(5)).expect("孙进程没写出 pid");
        assert!(
            process_is_running(grandchild),
            "kill 之前孙进程 {grandchild} 应当是活的"
        );

        kill(&mut handle).expect("kill 应当成功");

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if !process_is_running(grandchild) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "进程组 kill 之后孙进程 {grandchild} 仍在运行（kill 只杀了直接子进程）"
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[cfg(all(feature = "platform-native", unix))]
    #[test]
    fn pty_unicode_output_round_trips() {
        let mut handle =
            start(pty_spec("sh", &["-c", "printf 'héllo 世界 ✓\\n'"])).expect("PTY 应当能启动");
        let _ = poll_until_done(&mut handle, Duration::from_secs(5));
        let text = handle.stdout().text.clone();
        assert!(text.contains("héllo 世界 ✓"), "实际: {text:?}");
        assert!(!text.contains('\u{FFFD}'), "不能出现替换字符: {text:?}");
    }

    #[cfg(all(feature = "platform-native", unix))]
    #[test]
    fn pty_folds_stderr_into_the_master() {
        let mut handle =
            start(pty_spec("sh", &["-c", "printf err-only >&2"])).expect("PTY 应当能启动");
        let _ = poll_until_done(&mut handle, Duration::from_secs(5));
        assert!(
            handle.stdout().text.contains("err-only"),
            "PTY 下 stderr 必须汇入 master: {:?}",
            handle.stdout().text
        );
        assert_eq!(
            handle.stderr().text, "",
            "PTY 模式没有独立的 stderr 通道，不该两处都记"
        );
    }

    #[cfg(all(feature = "platform-native", unix))]
    #[test]
    fn pty_kill_after_exit_is_a_noop() {
        let mut handle = start(pty_spec("sh", &["-c", "echo done"])).expect("PTY 应当能启动");
        let seen = poll_until_done(&mut handle, Duration::from_secs(5));
        assert_eq!(seen.exit_code(), Some(0), "实际: {seen:?}");
        kill(&mut handle).expect("对已退出的 PTY 句柄 kill 应当是空操作");
        assert!(handle.stdout().text.contains("done"));
    }

    #[cfg(all(feature = "platform-native", unix))]
    #[test]
    fn pty_background_ignores_the_deadline() {
        let mut request = pty_spec("sh", &["-c", "sleep 5"]);
        request.timeout_ms = 50;
        request.background = true;
        let mut handle = start(request).expect("PTY 应当能启动");

        thread::sleep(Duration::from_millis(200));
        assert!(
            matches!(poll(&mut handle).expect("poll"), Poll::Running),
            "background 执行不应因为越过 deadline 报 TimedOut"
        );
        kill(&mut handle).expect("kill 应当成功");
    }

    #[cfg(all(feature = "platform-native", unix))]
    #[test]
    fn pty_env_and_cwd_are_honoured() {
        let dir = tempfile::Builder::new()
            .prefix("close-unified-exec-pty-cwd-")
            .tempdir_in("/tmp")
            .expect("在 /tmp 下建临时目录");
        let mut request =
            pty_spec("sh", &["-c", "printf '%s@%s\\n' \"$CLOSE_PTY_PROBE\" \"$(pwd -P)\""]);
        request.env = vec![("CLOSE_PTY_PROBE".to_string(), "pty-env".to_string())];
        request.cwd = Some(dir.path().to_path_buf());

        let mut handle = start(request).expect("PTY 应当能启动");
        let _ = poll_until_done(&mut handle, Duration::from_secs(5));

        let text = handle.stdout().text.clone();
        assert!(text.contains("pty-env@"), "env 没传进去: {text:?}");
        let expected = std::fs::canonicalize(dir.path()).expect("canonicalize 临时目录");
        assert!(
            text.contains(expected.to_string_lossy().as_ref()),
            "cwd 没生效（实际: {text:?}，期望含 {}）",
            expected.display()
        );
    }

    #[cfg(all(feature = "platform-native", unix))]
    #[test]
    fn pty_works_through_start_prepared() {
        // 策略必须在构造 Command 时套上，所以 start_prepared + pty 是真实调用路径。
        let mut cmd = Command::new(TEST_SHELL);
        cmd.arg("-c").arg("echo prepared-pty");
        let mut handle = start_prepared(cmd, pty_spec("ignored", &[]))
            .expect("start_prepared 应当支持 pty");
        assert!(handle.pty);
        let seen = poll_until_done(&mut handle, Duration::from_secs(5));
        assert_eq!(seen.exit_code(), Some(0), "实际: {seen:?}");
        assert!(handle.stdout().text.contains("prepared-pty"));
    }

    #[cfg(all(feature = "platform-native", unix))]
    #[test]
    fn pty_poll_reports_running_before_exit() {
        let mut handle = start(pty_spec("sh", &["-c", "sleep 0.3"])).expect("PTY 应当能启动");
        assert!(matches!(poll(&mut handle).expect("poll"), Poll::Running));
        let seen = poll_until_done(&mut handle, Duration::from_secs(5));
        assert_eq!(seen.exit_code(), Some(0), "实际: {seen:?}");
    }

    /// 非 PTY 路径的回归：管道模式下 isatty 必须是假，pty 标记必须是 false。
    #[test]
    fn pipe_mode_is_not_a_tty() {
        let mut handle = start(spec("sh", &["-c", "test -t 1 || echo pipe-ok"]))
            .expect("sh 应当能启动");
        assert!(!handle.pty, "管道句柄不该自称 PTY");
        let _ = poll_until_done(&mut handle, Duration::from_secs(5));
        assert!(handle.stdout().text.contains("pipe-ok"));
    }

    /// 管道句柄没有窗口可改：必须是 Unsupported，而不是假装成功。
    #[test]
    fn resize_on_a_pipe_handle_is_unsupported() {
        let mut handle = start(spec("sleep", &["5"])).expect("sleep 应当能启动");
        match handle.resize(24, 80) {
            Err(Error::Unsupported(_)) => {}
            other => panic!("管道句柄 resize 应当是 Unsupported，实际: {other:?}"),
        }
        kill(&mut handle).expect("kill 应当成功");
    }

    /// 开了 feature 但非 unix：pty 请求必须老实拒绝（与 unix 的真实现成对守卫）。
    #[cfg(all(feature = "platform-native", not(unix)))]
    #[test]
    fn pty_is_unsupported_off_unix() {
        match start(pty_spec("sh", &["-c", "echo hi"])) {
            Err(Error::Unsupported(_)) => {}
            other => panic!("非 unix 平台 pty 必须是 Unsupported，实际: {other:?}"),
        }
    }

    /// 默认构建：PTY 后端没编进来，pty 请求必须带着 feature 名字明确报错；
    /// 同一构建里非 PTY 路径照常工作（下面 pipe_mode_is_not_a_tty 覆盖）。
    #[cfg(not(feature = "platform-native"))]
    #[test]
    fn pty_without_the_feature_is_an_explicit_error() {
        let request = ExecRequest { pty: true, ..spec("sh", &["-c", "echo hi"]) };
        match start(request) {
            Err(Error::Unsupported(message)) => assert!(
                message.contains("platform-native"),
                "错误信息必须点明缺失的 feature，实际: {message}"
            ),
            other => panic!("未开启 platform-native 时 pty 必须是 Unsupported，实际: {other:?}"),
        }
        // resize 同样诚实：没有 PTY 后端就没有窗口可改。
        let mut handle = start(spec("echo", &["ok"])).expect("非 PTY 路径必须照常可用");
        match handle.resize(24, 80) {
            Err(Error::Unsupported(message)) => {
                assert!(message.contains("platform-native"), "实际: {message}")
            }
            other => panic!("默认构建 resize 必须报 Unsupported，实际: {other:?}"),
        }
        kill(&mut handle).expect("kill 应当成功");
    }

    #[test]
    fn poll_is_idempotent_after_exit() {
        let mut handle = start(spec("echo", &["stable"])).expect("echo 应当能启动");
        let first = poll_until_done(&mut handle, Duration::from_secs(5));
        let second = poll(&mut handle).expect("重复 poll 不应失败");

        assert_eq!(first, second);
        assert_eq!(second.exit_code(), Some(0));
        assert_eq!(handle.captured_stdout_bytes(), 7, "stable\\n 共 7 字节");
    }
}

// Portable shell for the unit tests: the pair keeps every target compiling,
// which is what platform-audit.py requires.
#[cfg(unix)]
const TEST_SHELL: &str = "/bin/sh";
#[cfg(not(unix))]
const TEST_SHELL: &str = "cmd";
