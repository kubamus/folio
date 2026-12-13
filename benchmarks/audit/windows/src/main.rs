//! Observe an ordinary Windows release on the controller's non-input desktop.
//! Invoke only the benchmark process's own accessible commands. Do not send input.
use serde_json::{Value, json};
use std::{
    env, fs,
    path::Path,
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, HWND, LPARAM, WPARAM},
        System::{
            Com::{
                CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
                CoUninitialize,
            },
            Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
            ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX},
            Threading::{OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ},
        },
        UI::{Accessibility::*, WindowsAndMessaging::*},
    },
    core::BOOL,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn tick() -> u64 {
    let (mut value, mut frequency) = (0, 0);
    // Both output arguments are stack-owned integers.
    unsafe {
        QueryPerformanceCounter(&mut value).unwrap();
        QueryPerformanceFrequency(&mut frequency).unwrap();
    }
    (value as u128 * 1_000_000_000 / frequency as u128) as u64
}

struct Search {
    pid: u32,
    found: HWND,
}

unsafe extern "system" fn find_window(hwnd: HWND, data: LPARAM) -> BOOL {
    // EnumWindows calls synchronously, with a pointer to our local search.
    let search = unsafe { &mut *(data.0 as *mut Search) };
    let mut pid = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == search.pid && IsWindowVisible(hwnd).as_bool() && GetWindowTextLengthW(hwnd) > 0 {
            search.found = hwnd;
            return false.into();
        }
    }
    true.into()
}

fn window(pid: u32) -> Result<HWND> {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut search = Search {
        pid,
        found: HWND::default(),
    };
    while Instant::now() < deadline {
        // The callback stops enumeration once this process owns a visible window.
        unsafe {
            let _ = EnumWindows(
                Some(find_window),
                LPARAM(std::ptr::from_mut(&mut search) as isize),
            );
        }
        if !search.found.is_invalid() {
            return Ok(search.found);
        }
        thread::sleep(Duration::from_millis(2));
    }
    Err("No visible audit window".into())
}

fn memory(pid: u32) -> Result<(usize, usize)> {
    let mut info = PROCESS_MEMORY_COUNTERS_EX::default();
    let size = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    info.cb = size;
    // The EX structure starts with PROCESS_MEMORY_COUNTERS and carries its size.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, false, pid)?;
        let result = K32GetProcessMemoryInfo(handle, std::ptr::from_mut(&mut info).cast(), size);
        let _ = CloseHandle(handle);
        result.ok()?;
    }
    Ok((info.PrivateUsage, info.PeakPagefileUsage))
}

#[derive(Default)]
struct Snapshot {
    time: u64,
    files: Vec<String>,
    buttons: Vec<(String, IUIAutomationInvokePattern)>,
    status: String,
}

impl Snapshot {
    fn pattern(&self, label: &str) -> Result<&IUIAutomationInvokePattern> {
        let mut matches = self.buttons.iter().filter(|(name, _)| name == label);
        let pattern = &matches.next().ok_or_else(|| format!("Missing {label}"))?.1;
        if matches.next().is_some() {
            return Err(format!("Ambiguous {label}").into());
        }
        Ok(pattern)
    }

    fn tab_labels(&self) -> usize {
        self.buttons
            .iter()
            .filter(|(name, _)| name == "listing")
            .count()
    }

    fn has_file(&self) -> bool {
        self.files.iter().any(|name| {
            name.starts_with("match-") || name.starts_with("other-") || name == "z-image.png"
        })
    }
}

struct Observer {
    root: IUIAutomationElement,
    cache: IUIAutomationCacheRequest,
    condition: IUIAutomationCondition,
}

impl Observer {
    fn new(client: &IUIAutomation2, hwnd: HWND, pid: u32) -> Result<Self> {
        // The window handle was resolved on this desktop. Check ownership
        // again before invoking anything, then use only this root's descendants.
        unsafe {
            let root = client
                .ElementFromHandle(hwnd)
                .map_err(|e| format!("UIA root: {e:?}"))?;
            if root.CurrentProcessId()? as u32 != pid {
                return Err("Wrong process".into());
            }
            let cache = client.CreateCacheRequest()?;
            for property in [
                UIA_ControlTypePropertyId,
                UIA_NamePropertyId,
                UIA_IsEnabledPropertyId,
                UIA_IsOffscreenPropertyId,
                UIA_BoundingRectanglePropertyId,
            ] {
                cache.AddProperty(property)?;
            }
            cache.AddPattern(UIA_InvokePatternId)?;
            Ok(Self {
                root,
                cache,
                condition: client.CreateTrueCondition()?,
            })
        }
    }

    fn read(&self) -> Result<Snapshot> {
        // A single provider round trip supplies all properties in one snapshot.
        unsafe {
            let nodes =
                self.root
                    .FindAllBuildCache(TreeScope_Descendants, &self.condition, &self.cache)?;
            let mut view = Snapshot {
                time: tick(),
                ..Snapshot::default()
            };
            for index in 0..nodes.Length()? {
                let node = nodes.GetElement(index)?;
                let bounds = node.CachedBoundingRectangle()?;
                if !node.CachedIsEnabled()?.as_bool()
                    || node.CachedIsOffscreen()?.as_bool()
                    || bounds.right <= bounds.left
                    || bounds.bottom <= bounds.top
                {
                    continue;
                }
                let name = node.CachedName()?.to_string();
                let role = node.CachedControlType()?;
                if role == UIA_ButtonControlTypeId {
                    if let Ok(pattern) =
                        node.GetCachedPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                    {
                        view.buttons.push((name, pattern));
                    }
                } else if role == UIA_ListItemControlTypeId {
                    view.files.push(name)
                } else if role == UIA_StatusBarControlTypeId {
                    view.status = name
                }
            }
            Ok(view)
        }
    }

    fn until(&self, mut ready: impl FnMut(&Snapshot) -> bool) -> Result<Snapshot> {
        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            let view = match self.read() {
                Ok(snapshot) => snapshot,
                Err(error)
                    if Instant::now() < deadline && error.to_string().contains("0x80040201") =>
                {
                    thread::sleep(Duration::from_millis(2));
                    continue;
                }
                Err(error) => return Err(format!("Snapshot: {error:?}").into()),
            };
            if ready(&view) {
                return Ok(view);
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "Timeout, status {:?}, rows {:?}, buttons {:?}",
                    view.status,
                    view.files,
                    view.buttons
                        .iter()
                        .map(|(name, _)| name)
                        .collect::<Vec<_>>()
                )
                .into());
            }
            thread::sleep(Duration::from_millis(2));
        }
    }
}

fn invoke(view: &Snapshot, name: &str) -> Result<(u64, u64)> {
    let pattern = view.pattern(name)?;
    let start = tick();
    // The cached pattern belongs to the validated benchmark window.
    unsafe {
        pattern
            .Invoke()
            .map_err(|error| format!("Invoking {name}: {error:?}"))?;
    }
    Ok((start, tick() - start))
}

fn run(client: &IUIAutomation2, trial: &Value) -> Result<Value> {
    let pid = trial["process"].as_u64().ok_or("Missing process")? as u32;
    let launch = trial["launch"].as_u64().ok_or("Missing launch stamp")?;
    let status = format!("{} items", trial["entries"]);
    let hwnd = window(pid)?;
    let deadline = Instant::now() + Duration::from_secs(8);
    let observer = loop {
        match Observer::new(client, hwnd, pid) {
            Ok(available) => break available,
            Err(error) if Instant::now() < deadline && error.to_string().contains("0x80040201") => {
                thread::sleep(Duration::from_millis(2))
            }
            Err(error) => return Err(format!("Startup: {error:?}").into()),
        }
    };
    let (mut interactive, mut file) = (None, None);
    let first = observer.until(|view| {
        if view.pattern("New tab").is_ok() {
            interactive.get_or_insert(view.time - launch);
        }
        if view.has_file() {
            file.get_or_insert(view.time - launch);
        }
        interactive.is_some() && file.is_some() && view.status == status
    })?;
    let (private, peak) = memory(pid)?;
    thread::sleep(Duration::from_millis(120));
    let initial = observer.until(|view| view.has_file() && view.status == status)?;
    let labels = initial.tab_labels();
    let (start, create_call) = invoke(&initial, "New tab")?;
    let second = observer.until(|view| view.tab_labels() == labels + 1 && view.has_file())?;
    let created = second.time - start;
    let complete =
        observer.until(|view| view.status == status && view.tab_labels() == labels + 1)?;
    let (start, up_call) = invoke(&complete, "Parent folder")?;
    let parent = observer.until(|view| {
        view.status == "2 items" && view.files == ["listing", "work"] && view.tab_labels() == 1
    })?;
    let up = parent.time - start;
    let (start, switch_call) = invoke(&parent, "listing")?;
    let switched = observer.until(Snapshot::has_file)?.time - start;
    let final_view = observer.until(|view| view.status == status && view.has_file())?;
    invoke(&final_view, "Close tab")?;
    observer.until(|view| view.status == "2 items" && view.tab_labels() == 0)?;
    // Close only our initial window. The controller checks the exit code.
    unsafe {
        PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0))?;
    }
    Ok(
        json!({"interactive_ns":interactive,"file_row_ns":file,"complete_ui_ns":first.time-launch,
       "private_loaded_bytes":private,"peak_commit_bytes":peak,"new_invoke_ns":create_call,
       "up_invoke_ns":up_call,"switch_invoke_ns":switch_call,"tab_create_ns":created,
       "navigate_up_ns":up,"tab_switch_ns":switched}),
    )
}

fn serve(channel: &Path) -> Result<()> {
    // Disabling automatic focus prevents UIA trying to activate an inactive
    // desktop before each command. No mouse or keyboard events are generated.
    let client: IUIAutomation2 =
        unsafe { CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)? };
    unsafe {
        client.SetAutoSetFocus(false)?;
    }
    fs::write(channel.join("ready"), "ready")?;
    let request = channel.join("request.json");
    let mut deadline = Instant::now() + Duration::from_secs(60);
    while !channel.join("stop").exists() {
        if !request.exists() {
            if Instant::now() >= deadline {
                return Err("No controller".into());
            }
            thread::sleep(Duration::from_millis(2));
            continue;
        }
        let trial = serde_json::from_slice(&fs::read(&request)?)?;
        fs::remove_file(&request)?;
        let row = run(&client, &trial)?;
        fs::write(channel.join("response.tmp"), row.to_string())?;
        fs::rename(channel.join("response.tmp"), channel.join("result.json"))?;
        deadline = Instant::now() + Duration::from_secs(60);
    }
    Ok(())
}

fn main() -> Result<()> {
    let channel = env::args_os()
        .nth(1)
        .ok_or("Missing private control directory")?;
    // UIA clients run in the multithreaded apartment. Release COM objects
    // before tearing down the apartment on this thread.
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? }
    let result = serve(Path::new(&channel));
    unsafe { CoUninitialize() };
    result
}
