use atelier_prompt_manager::{
    api,
    file_tx::FileEngine,
    fs_guard::ApprovedRoot,
    model::WorkspaceStore,
    presets,
    security::{InstanceLock, Security},
};
use std::{
    io::{self, Write},
    net::{Ipv4Addr, SocketAddrV4},
    path::PathBuf,
    process::ExitCode,
    time::Duration,
};

#[tokio::main]
async fn main() -> ExitCode {
    let interactive = !std::env::args_os().skip(1).any(|arg| {
        matches!(
            arg.to_str(),
            Some("--no-open" | "--print-launch-url" | "--version")
        )
    });
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("ATELIER: {error}");
            #[cfg(windows)]
            if interactive {
                show_startup_error(&error);
            }
            #[cfg(not(windows))]
            let _ = interactive;
            ExitCode::FAILURE
        }
    }
}

async fn run() -> io::Result<()> {
    let mut dev_demo = false;
    let mut print_launch_url = false;
    let mut no_open = false;
    let mut data_dir = None;
    let mut port = 0;
    let mut isolated_root = None;
    let mut selections = Vec::new();
    let mut args = std::env::args_os().skip(1);
    while let Some(argument) = args.next() {
        match argument.to_str() {
            Some("--dev-demo") => dev_demo = true,
            Some("--print-launch-url") => print_launch_url = true,
            Some("--no-open") => no_open = true,
            Some("--version") => {
                println!("ATELIER {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            Some("--data-dir") => {
                data_dir = Some(PathBuf::from(
                    args.next()
                        .ok_or_else(|| invalid("--data-dir requires a directory"))?,
                ))
            }
            Some("--port") => {
                port = args
                    .next()
                    .and_then(|value| value.to_str()?.parse().ok())
                    .ok_or_else(|| invalid("--port requires a port number"))?
            }
            Some("--isolated-root") => {
                isolated_root =
                    Some(PathBuf::from(args.next().ok_or_else(|| {
                        invalid("--isolated-root requires a directory")
                    })?))
            }
            Some("--isolated-selection") => selections
                .push(PathBuf::from(args.next().ok_or_else(|| {
                    invalid("--isolated-selection requires a file or directory")
                })?)),
            _ => return Err(invalid("unknown ATELIER argument")),
        }
    }

    let data_dir = data_dir.map_or_else(default_data_dir, Ok)?;
    let isolated = isolated_root
        .as_deref()
        .map(ApprovedRoot::approve)
        .transpose()?;
    if isolated.is_none() && !selections.is_empty() {
        return Err(invalid("isolated selections require --isolated-root"));
    }
    if let Some(root) = &isolated {
        let absolute = std::path::absolute(&data_dir)?;
        let ancestor = absolute
            .parent()
            .ok_or_else(|| invalid("data directory must have a parent"))?;
        if !ApprovedRoot::approve(ancestor)?
            .path()
            .starts_with(root.path())
        {
            return Err(invalid("data directory must be inside the isolated root"));
        }
        for selection in &selections {
            let selected = if std::fs::symlink_metadata(selection)?.is_file() {
                let parent = selection
                    .parent()
                    .ok_or_else(|| invalid("selection must have a parent"))?;
                let name = selection
                    .file_name()
                    .ok_or_else(|| invalid("selection must have a filename"))?;
                let selected = ApprovedRoot::approve(parent)?;
                selected
                    .authorize(std::path::Path::new(name))?
                    .revalidate()?;
                selected
            } else {
                ApprovedRoot::approve(selection)?
            };
            if !selected.path().starts_with(root.path()) {
                return Err(invalid("selection must be inside the isolated root"));
            }
        }
        match std::fs::symlink_metadata(&absolute) {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                std::fs::create_dir(&absolute)?
            }
            Err(error) => return Err(error),
        }
        if !ApprovedRoot::approve(&absolute)?
            .path()
            .starts_with(root.path())
        {
            return Err(invalid("data directory must be inside the isolated root"));
        }
    }
    let _instance = InstanceLock::acquire(&data_dir)?;
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from);
    let codex = std::env::var_os("CODEX_HOME").map(PathBuf::from);
    let claude = std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from);
    let workspace =
        presets::initial_workspace(home.as_deref(), codex.as_deref(), claude.as_deref());
    let mut store = WorkspaceStore::open(&data_dir, workspace).map_err(io::Error::other)?;
    let engine = if let Some(root) = &isolated {
        FileEngine::isolated(&data_dir, root.clone()).map_err(io::Error::other)?
    } else {
        FileEngine::new(&data_dir)
    };
    if store.view().is_ok() && engine.recover(&mut store).is_err() {
        eprintln!("ATELIER: a file transaction requires review");
    }

    let listener =
        tokio::net::TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port)).await?;
    let address = listener.local_addr()?;
    let ticket_ttl = Duration::from_secs(120);
    let (security, ticket) = Security::new(address, ticket_ttl)?;
    let automatic = !print_launch_url && !no_open;
    let manual_ticket = if automatic {
        security.issue_startup_ticket(ticket_ttl)?
    } else {
        ticket.clone()
    };
    println!("ATELIER preview: http://{address}/");
    println!("ATELIER startup: http://{address}/start#ticket={manual_ticket}");
    io::stdout().flush()?;
    if automatic
        && let Err(error) = open_browser(&format!("http://{address}/start#ticket={ticket}"))
    {
        eprintln!("ATELIER: {error} 请复制上面的完整启动地址，在浏览器中打开。");
    }
    let (shutdown, mut stopped) = tokio::sync::watch::channel(false);
    let app = api::local_router(
        dev_demo,
        security,
        store,
        engine,
        isolated,
        selections,
        shutdown.clone(),
    )?;
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            #[cfg(windows)]
            install_console_handler();
            while !*stopped.borrow() {
                tokio::select! {
                    _ = stopped.changed() => {},
                    _ = tokio::time::sleep(Duration::from_millis(100)) => {
                        #[cfg(windows)]
                        if CONSOLE_STOP.load(std::sync::atomic::Ordering::Relaxed) {
                            shutdown.send_replace(true);
                        }
                    }
                }
            }
        })
        .await
}

#[cfg(windows)]
fn show_startup_error(error: &io::Error) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        MB_ICONERROR, MB_OK, MB_SETFOREGROUND, MessageBoxW,
    };
    let message = if error.kind() == io::ErrorKind::AlreadyExists
        && error.to_string().starts_with("ATELIER is already running")
    {
        "同一个工作区已有 ATELIER 在运行。\n\n请回到旧工作台，点击右上角「退出」并确认保存，再双击新版。\n如果旧网页已关闭，可在旧版 ATELIER 的控制台窗口按 Ctrl+C 退出。".to_owned()
    } else {
        format!("ATELIER 无法启动。\n\n{error}")
    };
    let title: Vec<u16> = "ATELIER 启动提示".encode_utf16().chain([0]).collect();
    let message: Vec<u16> = message
        .replace('\0', " ")
        .encode_utf16()
        .chain([0])
        .collect();
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            message.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONERROR | MB_SETFOREGROUND,
        );
    }
}

#[cfg(windows)]
static CONSOLE_STOP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(windows)]
fn install_console_handler() {
    use windows_sys::Win32::System::Console::{
        CTRL_BREAK_EVENT, CTRL_C_EVENT, SetConsoleCtrlHandler,
    };
    unsafe extern "system" fn handler(event: u32) -> i32 {
        if matches!(event, CTRL_C_EVENT | CTRL_BREAK_EVENT) {
            CONSOLE_STOP.store(true, std::sync::atomic::Ordering::Relaxed);
            1
        } else {
            0
        }
    }
    // The handler only changes a static atomic and lives until process exit.
    unsafe {
        SetConsoleCtrlHandler(Some(handler), 1);
    }
}

#[cfg(windows)]
fn open_browser(url: &str) -> io::Result<()> {
    use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
    let verb: Vec<u16> = "open\0".encode_utf16().collect();
    let url: Vec<u16> = url.encode_utf16().chain([0]).collect();
    // The browser launch uses a fixed loopback URL and owned NUL-terminated strings.
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            url.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if result as usize > 32 {
        Ok(())
    } else {
        Err(io::Error::other(
            "无法打开 Windows 默认浏览器。请检查系统的默认浏览器设置后重试。",
        ))
    }
}

#[cfg(not(windows))]
fn open_browser(url: &str) -> io::Result<()> {
    let command = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    std::process::Command::new(command).arg(url).spawn()?;
    Ok(())
}

fn default_data_dir() -> io::Result<PathBuf> {
    #[cfg(windows)]
    let base = std::env::var_os("APPDATA").map(PathBuf::from);
    #[cfg(not(windows))]
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|path| PathBuf::from(path).join(".config")));
    base.map(|path| path.join("atelier-prompt-manager"))
        .ok_or_else(|| invalid("specify --data-dir"))
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}
