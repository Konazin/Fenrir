use std::{
    env, fs,
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Mutex,
    },
    time::Duration,
};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Emitter, Manager, State, Window, WindowEvent, Wry,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
};

const MAX_PAYLOAD: usize = 64 * 1024;
static NEXT_REQUEST_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
enum CloseBehavior {
    #[default]
    MinimizeToTray,
    ExitInterface,
    AskAlways,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CloseAction {
    Hide,
    ExitInterface,
    Ask,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrayMenuAction {
    Open,
    Hide,
    StopSession,
    RestoreMemoryLow,
    ExitInterface,
    ExitCompletely,
}

fn tray_menu_action(id: &str) -> Option<TrayMenuAction> {
    match id {
        "tray-open" => Some(TrayMenuAction::Open),
        "tray-hide" => Some(TrayMenuAction::Hide),
        "tray-stop" => Some(TrayMenuAction::StopSession),
        "tray-restore" => Some(TrayMenuAction::RestoreMemoryLow),
        "tray-exit-interface" => Some(TrayMenuAction::ExitInterface),
        "tray-exit-completely" => Some(TrayMenuAction::ExitCompletely),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CompleteExitAction {
    ExitNow,
    ConfirmAndWaitForRollback,
}

fn complete_exit_action(active_session: bool) -> CompleteExitAction {
    if active_session {
        CompleteExitAction::ConfirmAndWaitForRollback
    } else {
        CompleteExitAction::ExitNow
    }
}

fn close_action(behavior: CloseBehavior, tray_available: bool) -> CloseAction {
    match (behavior, tray_available) {
        (CloseBehavior::MinimizeToTray, true) => CloseAction::Hide,
        (CloseBehavior::MinimizeToTray | CloseBehavior::ExitInterface, _) => {
            CloseAction::ExitInterface
        }
        (CloseBehavior::AskAlways, _) => CloseAction::Ask,
    }
}

#[derive(Default)]
struct TrayState {
    available: AtomicBool,
    active_session: AtomicBool,
    alert_only: AtomicBool,
    close_behavior: Mutex<CloseBehavior>,
    session_id: Mutex<Option<String>>,
    policy_item: Mutex<Option<MenuItem<Wry>>>,
    session_item: Mutex<Option<MenuItem<Wry>>>,
    mode_item: Mutex<Option<MenuItem<Wry>>>,
}

#[derive(Serialize)]
struct TrayStatus {
    available: bool,
    close_behavior: CloseBehavior,
    visibility: &'static str,
}

async fn send_envelope(envelope: Value) -> Result<Value, String> {
    let uid = unsafe { libc::geteuid() };
    let base = env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(format!("/tmp/fenrir-{uid}")));
    let path = base.join("fenrir/fenrir.sock");
    let metadata = path
        .symlink_metadata()
        .map_err(|error| format!("daemon desconectado: {error}"))?;
    if !metadata.file_type().is_socket() || metadata.uid() != uid || metadata.mode() & 0o077 != 0 {
        return Err("socket Fenrir recusado por owner/tipo/permissões".to_owned());
    }
    let payload = serde_json::to_vec(&envelope).map_err(|error| error.to_string())?;
    if payload.is_empty() || payload.len() > MAX_PAYLOAD {
        return Err("mensagem IPC fora do limite".to_owned());
    }
    tokio::time::timeout(Duration::from_secs(2), async move {
        let mut stream = UnixStream::connect(&path)
            .await
            .map_err(|error| error.to_string())?;
        stream
            .write_u32(payload.len() as u32)
            .await
            .map_err(|error| error.to_string())?;
        stream
            .write_all(&payload)
            .await
            .map_err(|error| error.to_string())?;
        let length = stream.read_u32().await.map_err(|error| error.to_string())? as usize;
        if length == 0 || length > MAX_PAYLOAD {
            return Err("resposta IPC fora do limite".to_owned());
        }
        let mut response = vec![0; length];
        stream
            .read_exact(&mut response)
            .await
            .map_err(|error| error.to_string())?;
        serde_json::from_slice(&response).map_err(|error| error.to_string())
    })
    .await
    .map_err(|_| "timeout de 2s no daemon Fenrir".to_owned())?
}

async fn daemon_request(request: Value) -> Result<Value, String> {
    send_envelope(json!({
        "version": "FENRIR_IPC_V1",
        "id": NEXT_REQUEST_ID.fetch_add(1, Ordering::Relaxed),
        "request": request,
    }))
    .await
}

#[tauri::command]
async fn fenrir_request(envelope: Value) -> Result<Value, String> {
    send_envelope(envelope).await
}

#[tauri::command]
fn tray_status(app: AppHandle, state: State<'_, TrayState>) -> TrayStatus {
    let visibility = app
        .get_webview_window("main")
        .map(|window| {
            if !window.is_visible().unwrap_or(true) {
                "hidden"
            } else if window.is_minimized().unwrap_or(false) {
                "minimized"
            } else {
                "visible"
            }
        })
        .unwrap_or("hidden");
    TrayStatus {
        available: state.available.load(Ordering::Relaxed),
        close_behavior: state
            .close_behavior
            .lock()
            .map(|value| *value)
            .unwrap_or_default(),
        visibility,
    }
}

#[tauri::command]
fn configure_close_behavior(
    behavior: CloseBehavior,
    state: State<'_, TrayState>,
) -> Result<(), String> {
    *state
        .close_behavior
        .lock()
        .map_err(|_| "preferência de fechamento indisponível")? = behavior;
    Ok(())
}

#[tauri::command]
fn update_tray_summary(
    app: AppHandle,
    policy: Option<String>,
    session: Option<String>,
    session_id: Option<String>,
    mode: Option<String>,
    active: bool,
    state: State<'_, TrayState>,
) -> Result<(), String> {
    state.active_session.store(active, Ordering::Relaxed);
    *state
        .session_id
        .lock()
        .map_err(|_| "estado da sessão indisponível")? = session_id;
    set_menu_text(
        &state.policy_item,
        format!("Estado: {}", policy.as_deref().unwrap_or("Normal")),
    )?;
    set_menu_text(
        &state.session_item,
        format!("Sessão: {}", session.as_deref().unwrap_or("nenhuma")),
    )?;
    set_menu_text(
        &state.mode_item,
        format!("Modo: {}", mode.as_deref().unwrap_or("—")),
    )?;
    if state.alert_only.load(Ordering::Relaxed)
        && matches!(policy.as_deref(), Some("Critical" | "Emergency"))
    {
        show_window(&app);
    }
    Ok(())
}

#[tauri::command]
fn exit_interface(app: AppHandle) {
    app.exit(0);
}

#[tauri::command]
fn hide_interface(app: AppHandle) {
    hide_window(&app);
}

#[tauri::command]
fn apply_startup_preference(preference: String) -> Result<(), String> {
    match preference.as_str() {
        "nothing" => {
            set_daemon_login(false)?;
            remove_ui_autostart()
        }
        "daemon" => {
            set_daemon_login(true)?;
            remove_ui_autostart()
        }
        "ui" => {
            set_daemon_login(true)?;
            install_ui_autostart(None)
        }
        "hidden" => {
            set_daemon_login(true)?;
            install_ui_autostart(Some("--hidden"))
        }
        "alert-only" => {
            set_daemon_login(true)?;
            install_ui_autostart(Some("--alert-only"))
        }
        _ => Err("preferência de inicialização desconhecida".to_owned()),
    }
}

fn set_daemon_login(enabled: bool) -> Result<(), String> {
    let action = if enabled { "enable" } else { "disable" };
    let output = Command::new("systemctl")
        .args(["--user", action, "fenrir-daemon.service"])
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("não foi possível executar systemctl --user: {error}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "systemctl --user {action} falhou: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

fn autostart_path() -> Result<PathBuf, String> {
    let config = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .ok_or_else(|| "diretório de configuração do usuário indisponível".to_owned())?;
    Ok(config.join("autostart/fenrir-session-console.desktop"))
}

fn install_ui_autostart(argument: Option<&str>) -> Result<(), String> {
    let path = autostart_path()?;
    let directory = path
        .parent()
        .ok_or_else(|| "autostart inválido".to_owned())?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)
        .map_err(|error| error.to_string())?;
    let executable = env::current_exe().map_err(|error| error.to_string())?;
    let executable = desktop_quote(&executable)?;
    let argument = argument.map_or(String::new(), |value| format!(" {value}"));
    let contents = format!(
        "[Desktop Entry]\nType=Application\nName=Fenrir Game Session\nExec={executable}{argument}\nTerminal=false\nX-GNOME-Autostart-enabled=true\n"
    );
    let temporary = path.with_extension(format!("desktop.{}.tmp", std::process::id()));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)
        .map_err(|error| error.to_string())?;
    file.write_all(contents.as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(|error| error.to_string())?;
    fs::rename(&temporary, &path).map_err(|error| error.to_string())?;
    fs::File::open(directory)
        .and_then(|file| file.sync_all())
        .map_err(|error| error.to_string())
}

fn remove_ui_autostart() -> Result<(), String> {
    let path = autostart_path()?;
    match path.symlink_metadata() {
        Ok(metadata)
            if metadata.file_type().is_file()
                && !metadata.file_type().is_symlink()
                && metadata.uid() == unsafe { libc::geteuid() } =>
        {
            fs::remove_file(path).map_err(|error| error.to_string())
        }
        Ok(_) => Err("autostart inseguro; recusando remover".to_owned()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.to_string()),
    }
}

fn desktop_quote(path: &Path) -> Result<String, String> {
    let value = path
        .to_str()
        .ok_or_else(|| "caminho da UI não é UTF-8".to_owned())?;
    if value.contains(['\n', '\r']) {
        return Err("caminho da UI contém quebra de linha".to_owned());
    }
    Ok(format!(
        "\"{}\"",
        value.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}

#[tauri::command]
async fn exit_completely(app: AppHandle, state: State<'_, TrayState>) -> Result<(), String> {
    if state.active_session.load(Ordering::Relaxed) {
        finish_daemon_session().await?;
    }
    app.exit(0);
    Ok(())
}

fn set_menu_text(item: &Mutex<Option<MenuItem<Wry>>>, text: String) -> Result<(), String> {
    if let Some(item) = item
        .lock()
        .map_err(|_| "menu da bandeja indisponível")?
        .as_ref()
    {
        item.set_text(text).map_err(|error| error.to_string())?;
    }
    Ok(())
}

async fn finish_daemon_session() -> Result<(), String> {
    let response = daemon_request(json!({ "type": "StopRuntime" })).await?;
    if !response.get("ok").and_then(Value::as_bool).unwrap_or(false) {
        return Err("daemon recusou a finalização da sessão".to_owned());
    }
    for _ in 0..40 {
        let status = daemon_request(json!({ "type": "GetStatus" })).await?;
        let running = status
            .pointer("/data/runtime/running")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !running {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    Err("timeout aguardando rollback/finalização do daemon".to_owned())
}

fn show_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
        let _ = window.emit("fenrir-ui-visibility", "visible");
    }
}

fn hide_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.hide();
        let _ = window.emit("fenrir-ui-visibility", "hidden");
    }
}

fn request_complete_exit(app: &AppHandle) {
    let state = app.state::<TrayState>();
    match complete_exit_action(state.active_session.load(Ordering::Relaxed)) {
        CompleteExitAction::ConfirmAndWaitForRollback => {
            show_window(app);
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.emit("fenrir-confirm-complete-exit", ());
            }
        }
        CompleteExitAction::ExitNow => app.exit(0),
    }
}

fn install_tray(app: &AppHandle) -> Result<(MenuItem<Wry>, MenuItem<Wry>, MenuItem<Wry>), String> {
    let open = MenuItem::with_id(app, "tray-open", "Abrir Fenrir", true, None::<&str>)
        .map_err(|error| error.to_string())?;
    let policy = MenuItem::with_id(app, "tray-policy", "Estado: Normal", false, None::<&str>)
        .map_err(|error| error.to_string())?;
    let session = MenuItem::with_id(app, "tray-session", "Sessão: nenhuma", false, None::<&str>)
        .map_err(|error| error.to_string())?;
    let mode = MenuItem::with_id(app, "tray-mode", "Modo: —", false, None::<&str>)
        .map_err(|error| error.to_string())?;
    let hide = MenuItem::with_id(app, "tray-hide", "Ocultar interface", true, None::<&str>)
        .map_err(|error| error.to_string())?;
    let stop = MenuItem::with_id(app, "tray-stop", "Parar sessão", true, None::<&str>)
        .map_err(|error| error.to_string())?;
    let restore = MenuItem::with_id(
        app,
        "tray-restore",
        "Restaurar memory.low",
        true,
        None::<&str>,
    )
    .map_err(|error| error.to_string())?;
    let exit_interface_item = MenuItem::with_id(
        app,
        "tray-exit-interface",
        "Encerrar interface e manter proteção",
        true,
        None::<&str>,
    )
    .map_err(|error| error.to_string())?;
    let exit = MenuItem::with_id(
        app,
        "tray-exit-completely",
        "Sair completamente",
        true,
        None::<&str>,
    )
    .map_err(|error| error.to_string())?;
    let separator = PredefinedMenuItem::separator(app).map_err(|error| error.to_string())?;
    let separator2 = PredefinedMenuItem::separator(app).map_err(|error| error.to_string())?;
    let menu = Menu::with_items(
        app,
        &[
            &open,
            &policy,
            &session,
            &mode,
            &separator,
            &hide,
            &stop,
            &restore,
            &exit_interface_item,
            &separator2,
            &exit,
        ],
    )
    .map_err(|error| error.to_string())?;
    let icon = app
        .default_window_icon()
        .cloned()
        .ok_or_else(|| "ícone padrão indisponível".to_owned())?;
    TrayIconBuilder::with_id("fenrir-tray")
        .menu(&menu)
        .icon(icon)
        .tooltip("Fenrir Game Session")
        .show_menu_on_left_click(false)
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_window(tray.app_handle());
            }
        })
        .on_menu_event(|app, event| match tray_menu_action(event.id().as_ref()) {
            Some(TrayMenuAction::Open) => show_window(app),
            Some(TrayMenuAction::Hide) => hide_window(app),
            Some(TrayMenuAction::ExitInterface) => app.exit(0),
            Some(TrayMenuAction::ExitCompletely) => request_complete_exit(app),
            Some(TrayMenuAction::StopSession) => {
                tauri::async_runtime::spawn(async {
                    let _ = daemon_request(json!({ "type": "StopRuntime" })).await;
                });
            }
            Some(TrayMenuAction::RestoreMemoryLow) => {
                let session_id = app
                    .state::<TrayState>()
                    .session_id
                    .lock()
                    .ok()
                    .and_then(|id| id.clone());
                if let Some(session_id) = session_id {
                    tauri::async_runtime::spawn(async move {
                        let _ = daemon_request(json!({
                            "type": "RestoreMemoryLow",
                            "session_id": session_id,
                        }))
                        .await;
                    });
                }
            }
            _ => {}
        })
        .build(app)
        .map_err(|error| error.to_string())?;
    Ok((policy, session, mode))
}

fn handle_close(window: &Window, event: &WindowEvent) {
    let WindowEvent::CloseRequested { api, .. } = event else {
        if matches!(event, WindowEvent::Resized(_)) && window.is_minimized().unwrap_or(false) {
            let _ = window.emit("fenrir-ui-visibility", "minimized");
        }
        return;
    };
    api.prevent_close();
    let app = window.app_handle();
    let state = app.state::<TrayState>();
    let behavior = state
        .close_behavior
        .lock()
        .map(|value| *value)
        .unwrap_or_default();
    match close_action(behavior, state.available.load(Ordering::Relaxed)) {
        CloseAction::Hide => hide_window(app),
        CloseAction::ExitInterface => app.exit(0),
        CloseAction::Ask => {
            let _ = window.emit("fenrir-close-requested", ());
        }
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .manage(TrayState::default())
        .setup(|app| {
            let state = app.state::<TrayState>();
            match install_tray(app.handle()) {
                Ok((policy, session, mode)) => {
                    *state.policy_item.lock().expect("tray policy lock") = Some(policy);
                    *state.session_item.lock().expect("tray session lock") = Some(session);
                    *state.mode_item.lock().expect("tray mode lock") = Some(mode);
                    state.available.store(true, Ordering::Relaxed);
                }
                Err(error) => {
                    state.available.store(false, Ordering::Relaxed);
                    eprintln!("Fenrir tray unavailable; using window fallback: {error}");
                }
            }
            let arguments = env::args().collect::<Vec<_>>();
            let hidden = arguments.iter().any(|argument| argument == "--hidden");
            let alert_only = arguments.iter().any(|argument| argument == "--alert-only");
            state.alert_only.store(alert_only, Ordering::Relaxed);
            if hidden || alert_only {
                hide_window(app.handle());
            }
            Ok(())
        })
        .on_window_event(handle_close)
        .invoke_handler(tauri::generate_handler![
            fenrir_request,
            tray_status,
            configure_close_behavior,
            update_tray_summary,
            exit_interface,
            hide_interface,
            apply_startup_preference,
            exit_completely,
        ])
        .run(tauri::generate_context!())
        .expect("failed to run Fenrir Game Session UI");
}

#[cfg(test)]
mod tests {
    use super::{
        close_action, complete_exit_action, tray_menu_action, CloseAction, CloseBehavior,
        CompleteExitAction, TrayMenuAction,
    };

    #[test]
    fn close_behavior_deserializes_only_known_safe_choices() {
        assert!(matches!(
            serde_json::from_str::<CloseBehavior>("\"minimize-to-tray\"").unwrap(),
            CloseBehavior::MinimizeToTray
        ));
        assert!(serde_json::from_str::<CloseBehavior>("\"stop-daemon\"").is_err());
    }

    #[test]
    fn unavailable_tray_falls_back_to_exiting_only_the_interface() {
        assert_eq!(
            close_action(CloseBehavior::MinimizeToTray, false),
            CloseAction::ExitInterface
        );
        assert_eq!(
            close_action(CloseBehavior::MinimizeToTray, true),
            CloseAction::Hide
        );
        assert_eq!(
            close_action(CloseBehavior::AskAlways, false),
            CloseAction::Ask
        );
    }

    #[test]
    fn tray_open_reopens_and_hide_does_not_exit_the_interface() {
        assert_eq!(tray_menu_action("tray-open"), Some(TrayMenuAction::Open));
        assert_eq!(tray_menu_action("tray-hide"), Some(TrayMenuAction::Hide));
        assert_eq!(tray_menu_action("unknown"), None);
    }

    #[test]
    fn complete_exit_requires_confirmation_and_rollback_for_active_session() {
        assert_eq!(
            complete_exit_action(true),
            CompleteExitAction::ConfirmAndWaitForRollback
        );
        assert_eq!(complete_exit_action(false), CompleteExitAction::ExitNow);
    }
}
