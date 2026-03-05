#![windows_subsystem = "windows"]

use serde::{Deserialize, Serialize};
use std::env;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use windows::Win32::Foundation::{CloseHandle, HWND, MAX_PATH, POINT};
use windows::Win32::System::ProcessStatus::K32GetProcessImageFileNameW;
use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ};
use windows::Win32::UI::WindowsAndMessaging::OCR_APPSTARTING;
use windows::Win32::UI::WindowsAndMessaging::OCR_CROSS;
use windows::Win32::UI::WindowsAndMessaging::OCR_HAND;
use windows::Win32::UI::WindowsAndMessaging::OCR_HELP;
use windows::Win32::UI::WindowsAndMessaging::OCR_IBEAM;
use windows::Win32::UI::WindowsAndMessaging::OCR_NO;
use windows::Win32::UI::WindowsAndMessaging::OCR_SIZEALL;
use windows::Win32::UI::WindowsAndMessaging::OCR_SIZENESW;
use windows::Win32::UI::WindowsAndMessaging::OCR_SIZENS;
use windows::Win32::UI::WindowsAndMessaging::OCR_SIZENWSE;
use windows::Win32::UI::WindowsAndMessaging::OCR_SIZEWE;
use windows::Win32::UI::WindowsAndMessaging::OCR_UP;
use windows::Win32::UI::WindowsAndMessaging::OCR_WAIT;
use windows::Win32::UI::WindowsAndMessaging::SYSTEM_CURSOR_ID;
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetWindowThreadProcessId, HCURSOR, IMAGE_CURSOR, LR_DEFAULTSIZE, LR_LOADFROMFILE,
    LoadImageW, OCR_NORMAL, SetSystemCursor, WindowFromPoint,
};
use windows::core::{HSTRING, PCWSTR};

// --- 1. JSON 구조체 정의 (.cman 파일) ---
#[derive(Debug, Serialize, Deserialize, Clone)]
struct Profile {
    name: String,
    normal: Option<String>,
    helpsel: Option<String>,
    working: Option<String>,
    busy: Option<String>,
    cross: Option<String>,
    beam: Option<String>,
    hand: Option<String>,
    unavail: Option<String>,
    vertical: Option<String>,
    horizontal: Option<String>,
    diagonal1: Option<String>,
    diagonal2: Option<String>,
    movesel: Option<String>,
    altersel: Option<String>,
    link: Option<String>,
    size: Option<u32>,
}

impl Profile {
    pub fn apply_all(&self) {
        [
            OCR_NORMAL,
            OCR_HELP,
            OCR_APPSTARTING,
            OCR_WAIT,
            OCR_CROSS,
            OCR_IBEAM,
            OCR_HAND,
            OCR_NO,
            OCR_SIZENS,
            OCR_SIZEWE,
            OCR_SIZENWSE,
            OCR_SIZENESW,
            OCR_SIZEALL,
            OCR_UP,
        ]
        .into_iter()
        .for_each(|id| self.apply(id));
    }

    fn apply(&self, cur_id: SYSTEM_CURSOR_ID) {
        let str = match cur_id {
            OCR_NORMAL => &self.normal,
            OCR_HELP => &self.helpsel,
            OCR_APPSTARTING => &self.working,
            OCR_WAIT => &self.busy,
            OCR_CROSS => &self.cross,
            OCR_IBEAM => &self.beam,
            OCR_HAND => &self.hand,
            OCR_NO => &self.unavail,
            OCR_SIZENS => &self.vertical,
            OCR_SIZEWE => &self.horizontal,
            OCR_SIZENWSE => &self.diagonal1,
            OCR_SIZENESW => &self.diagonal2,
            OCR_SIZEALL => &self.movesel,
            OCR_UP => &self.altersel,
            _ => return,
        };

        if let Some(cursor_name) = str {
            unsafe {
                let path = HSTRING::from(cursor_name);
                let cx = self.size.unwrap_or(0) as i32;
                let cy = self.size.unwrap_or(0) as i32;

                let flags = if cx == 0 {
                    LR_LOADFROMFILE | LR_DEFAULTSIZE
                } else {
                    LR_LOADFROMFILE
                };

                // LoadImageW를 사용하면 커서의 크기를 동적으로 설정할 수 있습니다.
                let h_image = LoadImageW(
                    None,
                    PCWSTR::from_raw(path.as_ptr()),
                    IMAGE_CURSOR,
                    cx,
                    cy,
                    flags,
                );

                if let Ok(handle) = h_image {
                    SetSystemCursor(HCURSOR(handle.0), cur_id).unwrap_or_else(|e| {
                        eprintln!("커서 적용 실패: {:?}", e);
                    });
                } else {
                    eprintln!("커서 파일 로드 실패: {}", cursor_name);
                }
            }
        }
    }
}

#[derive(Debug, Serialize, Deserialize, Clone)]
struct OnWindow {
    program_name: String,
    profile: String,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
struct CmanConfig {
    profiles: Vec<Profile>,
    on_window: Vec<OnWindow>,
    default_profile: String,
}

// 애플리케이션 상태
struct AppState {
    config: Option<CmanConfig>,
    current_profile_name: String,
}

const IPC_PORT: u16 = 48102; // 단일 인스턴스 통신용 포트

fn main() {
    let args: Vec<String> = env::args().collect();

    if args.len() > 1 && args[1] == "end" {
        if let Ok(mut stream) = TcpStream::connect(format!("127.0.0.1:{}", IPC_PORT)) {
            let _ = stream.write_all(b"STOP_PROCESS");
            println!("cman 프로세스 종료 신호를 보냈습니다.");
        } else {
            println!("실행 중인 cman 프로세스가 없습니다.");
        }
        return;
    }

    let file_path = if args.len() > 1 {
        args[1].clone()
    } else {
        String::new()
    };

    // --- 2. 단일 인스턴스 처리 및 IPC ---
    // 특정 포트로 바인딩을 시도합니다. 성공하면 이 프로세스가 메인입니다.
    match TcpListener::bind(format!("127.0.0.1:{}", IPC_PORT)) {
        Ok(listener) => {
            println!("cman 백그라운드 프로세스가 시작되었습니다.");
            let state = Arc::new(Mutex::new(AppState {
                config: None,
                current_profile_name: String::new(),
            }));

            // 초기 실행 시 파일 경로가 주어졌다면 설정 로드
            if !file_path.is_empty() {
                load_config(&file_path, &state);
            }

            // 새로운 .cman 실행을 감지하는 통신 스레드
            let ipc_state = Arc::clone(&state);
            thread::spawn(move || {
                for mut stream in listener.incoming().flatten() {
                    let mut msg = String::new();
                    if stream.read_to_string(&mut msg).is_ok() && !msg.is_empty() {
                        if msg == "STOP_PROCESS" {
                            println!("종료 요청을 받아 종료합니다.");
                            std::process::exit(0);
                        } else {
                            // 새로운 설정 파일 경로로 인식
                            load_config(&msg, &ipc_state);
                        }
                        println!("새로운 cman 설정 파일 수신: {}", msg);
                        load_config(&msg, &ipc_state);
                    }
                }
            });

            // 마우스 커서 추적 메인 루프 실행
            run_tracking_loop(state);
        }
        Err(_) => {
            // 이미 포트가 사용 중 (다른 cman이 실행 중)이라면 경로만 전달하고 종료
            if !file_path.is_empty() {
                if let Ok(mut stream) = TcpStream::connect(format!("127.0.0.1:{}", IPC_PORT)) {
                    let _ = stream.write_all(file_path.as_bytes());
                    println!("기존 실행 중인 cman 프로그램에 설정을 전달하고 종료합니다.");
                }
            } else {
                println!("cman이 이미 실행 중입니다.");
            }
        }
    }
}

// --- 3. 설정 파일 로드 함수 ---
fn load_config(path: &str, state: &Arc<Mutex<AppState>>) {
    if let Ok(data) = fs::read_to_string(path) {
        if let Ok(config) = serde_json::from_str::<CmanConfig>(&data) {
            println!("설정 로드 완료: 기본 프로필 '{}'", config.default_profile);
            let mut s = state.lock().unwrap();
            s.config = Some(config);
            // 다음 루프에서 즉시 프로필을 적용하도록 상태 초기화
            s.current_profile_name = String::new();
        } else {
            eprintln!("오류: cman (JSON) 파일 형식이 올바르지 않습니다.");
        }
    } else {
        eprintln!("오류: 파일을 읽을 수 없습니다. ({})", path);
    }
}

// --- 4. 마우스 포인터 모니터링 및 변경 루프 ---
fn run_tracking_loop(state: Arc<Mutex<AppState>>) {
    loop {
        thread::sleep(Duration::from_millis(150)); // 부하를 줄이기 위해 0.15초마다 확인

        let mut pt = POINT::default();
        unsafe {
            if GetCursorPos(&mut pt).is_ok() {
                let hwnd = WindowFromPoint(pt);
                let process_name = get_process_name_from_hwnd(hwnd);

                let mut s = state.lock().unwrap();
                if let Some(config) = &s.config {
                    let mut target_profile_name = config.default_profile.clone();

                    // 윈도우 규칙 매칭 (대소문자 구분 없이 프로그램 이름 비교)
                    for rule in &config.on_window {
                        if process_name
                            .to_lowercase()
                            .contains(&rule.program_name.to_lowercase())
                        {
                            target_profile_name = rule.profile.clone();
                            break;
                        }
                    }

                    // 프로필이 변경되어야 한다면 적용
                    if s.current_profile_name != target_profile_name
                        && let Some(prof) = config
                            .profiles
                            .iter()
                            .find(|p| p.name == target_profile_name)
                    {
                        prof.apply_all();
                        s.current_profile_name = target_profile_name;
                    }
                }
            }
        }
    }
}

// HWND를 이용해 실행 파일(.exe) 이름 추출
unsafe fn get_process_name_from_hwnd(hwnd: HWND) -> String {
    let mut pid = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    if pid == 0 {
        return String::new();
    }

    let h_process = unsafe {
        OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, false, pid).unwrap_or_default()
    };
    if h_process.is_invalid() {
        return String::new();
    }

    let mut buffer = [0u16; MAX_PATH as usize];
    let len = unsafe { K32GetProcessImageFileNameW(h_process, &mut buffer) };
    let _ = unsafe { CloseHandle(h_process) };

    if len > 0 {
        let full_path = String::from_utf16_lossy(&buffer[..len as usize]);
        // 파일 경로에서 마지막 \ 이후의 파일명(예: devenv.exe)만 추출
        if let Some(exe_name) = full_path.split('\\').next_back() {
            return exe_name.to_string();
        }
    }
    String::new()
}
