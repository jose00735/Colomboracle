//! Other AI programs holding the GPU at the same time as Colomboracle.
//!
//! A 14B translation model only fits the card if nothing else is using its memory. When
//! another `llama-server`, Ollama, LM Studio, ComfyUI… is resident, our model spills into
//! system RAM and translation crawls (minutes per line) without any error. This watcher
//! looks every few seconds at which processes hold video memory (Windows' "GPU Process
//! Memory" counters), lets the user close them from the app, and the translation waits
//! for that decision before loading the model.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use crate::activity::{Activity, Source};

const SCAN_EVERY: Duration = Duration::from_secs(15);
const GIB: u64 = 1 << 30;
/// A known AI program counts from this much video memory (an idle Ollama holds ~0).
const MIN_VRAM_KNOWN: u64 = GIB;
/// Anything else counts only if it holds this much (big enough to push our model out).
const MIN_VRAM_ANY: u64 = 4 * GIB;
/// Without GPU counters, a known AI program counts from this much RAM.
const MIN_RAM_KNOWN: u64 = 2 * GIB;

/// Executable names (lowercase, no `.exe`) of programs that run AI models.
const KNOWN_AI: &[&str] = &[
    "llama-server",
    "llama-cli",
    "llama-run",
    "llama-box",
    "llamafile",
    "ollama",
    "ollama_llama_server",
    "koboldcpp",
    "koboldcpp_nocuda",
    "lm studio",
    "lms",
    "jan",
    "gpt4all",
    "msty",
    "localai",
    "vllm",
    "text-generation-launcher",
    "whisper-server",
    "whisper-cli",
    "sd",
    "sd-server",
    "comfyui",
    "python",
    "pythonw",
];

/// Parents that just launched the process and won't restart it: no point offering to close them.
const LAUNCHERS: &[&str] = &[
    "explorer",
    "cmd",
    "powershell",
    "pwsh",
    "conhost",
    "openconsole",
    "windowsterminal",
    "wt",
    "bash",
    "code",
    "services",
    "svchost",
    "wininit",
    "winlogon",
    "userinit",
    "sihost",
    "taskhostw",
    "runtimebroker",
    "system",
];

/// A process outside Colomboracle that holds GPU memory.
#[derive(Debug, Clone, PartialEq)]
pub struct Rival {
    pub pid: u32,
    /// Executable name, e.g. `llama-server.exe`.
    pub name: String,
    /// Full path when Windows lets us read it.
    pub exe: String,
    /// Dedicated video memory, if the GPU counters are available.
    pub vram: Option<u64>,
    pub ram: u64,
    /// The program that started it and may start it again (e.g. Kalesa IA's `kalesa-estacion.exe`).
    pub parent: Option<Owner>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Owner {
    pub pid: u32,
    pub name: String,
}

impl Rival {
    /// What "never ask again" remembers: the path, or the name when the path is hidden.
    pub fn key(&self) -> String {
        if self.exe.is_empty() { self.name.to_lowercase() } else { self.exe.to_lowercase() }
    }

    /// "6.6 GB de video · 5.1 GB de RAM"
    pub fn usage(&self) -> String {
        let gb = |b: u64| format!("{:.1} GB", b as f64 / GIB as f64);
        match self.vram {
            Some(v) => format!("{} de video · {} de RAM", gb(v), gb(self.ram)),
            None => format!("{} de RAM", gb(self.ram)),
        }
    }
}

/// One process as seen in a scan (what the classification needs).
#[derive(Debug, Clone)]
struct Proc {
    pid: u32,
    parent: Option<u32>,
    name: String,
    exe: String,
    ram: u64,
}

fn stem(name: &str) -> String {
    let n = name.to_lowercase();
    n.strip_suffix(".exe").map(str::to_owned).unwrap_or(n)
}

/// Which processes are rivals. `vram` is None when the GPU counters can't be read.
fn classify(procs: &[Proc], vram: Option<&HashMap<u32, u64>>, me: u32, never: &HashSet<String>) -> Vec<Rival> {
    let by_pid: HashMap<u32, &Proc> = procs.iter().map(|p| (p.pid, p)).collect();
    // Ours: the app itself and everything it started (llama-server, the voice's Python…).
    let ours = |pid: u32| {
        let mut cur = Some(pid);
        for _ in 0..32 {
            match cur {
                Some(p) if p == me => return true,
                Some(p) => cur = by_pid.get(&p).and_then(|x| x.parent).filter(|&pp| pp != p),
                None => return false,
            }
        }
        false
    };
    let mut out: Vec<Rival> = procs
        .iter()
        .filter_map(|p| {
            let known = KNOWN_AI.contains(&stem(&p.name).as_str());
            let v = vram.map(|m| m.get(&p.pid).copied().unwrap_or(0));
            let heavy = match v {
                Some(v) => (known && v >= MIN_VRAM_KNOWN) || v >= MIN_VRAM_ANY,
                None => known && p.ram >= MIN_RAM_KNOWN,
            };
            if !heavy || ours(p.pid) {
                return None;
            }
            let parent = p
                .parent
                .and_then(|pp| by_pid.get(&pp))
                .filter(|pp| !LAUNCHERS.contains(&stem(&pp.name).as_str()))
                .map(|pp| Owner { pid: pp.pid, name: pp.name.clone() });
            let r = Rival { pid: p.pid, name: p.name.clone(), exe: p.exe.clone(), vram: v, ram: p.ram, parent };
            (!never.contains(&r.key())).then_some(r)
        })
        .collect();
    out.sort_by_key(|r| std::cmp::Reverse(r.vram.unwrap_or(r.ram)));
    out
}

/// "pid_20656_luid_0x00000000_0x00012457_phys_0" → 20656
fn pid_of_instance(name: &str) -> Option<u32> {
    let mut it = name.split('_');
    (it.next()? == "pid").then_some(())?;
    it.next()?.parse().ok()
}

/// Dedicated video memory per process (summed over adapters), from the PDH counters.
#[cfg(windows)]
fn vram_by_pid() -> Option<HashMap<u32, u64>> {
    use windows_sys::Win32::System::Performance::{
        PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_LARGE, PDH_MORE_DATA, PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData,
        PdhGetFormattedCounterArrayW, PdhOpenQueryW,
    };
    let path: Vec<u16> = "\\GPU Process Memory(*)\\Dedicated Usage\0".encode_utf16().collect();
    unsafe {
        let mut q = 0isize;
        if PdhOpenQueryW(std::ptr::null(), 0, &mut q) != 0 {
            return None;
        }
        let mut out = None;
        let mut c = 0isize;
        if PdhAddEnglishCounterW(q, path.as_ptr(), 0, &mut c) == 0 && PdhCollectQueryData(q) == 0 {
            let (mut size, mut count) = (0u32, 0u32);
            if PdhGetFormattedCounterArrayW(c, PDH_FMT_LARGE, &mut size, &mut count, std::ptr::null_mut()) == PDH_MORE_DATA {
                // Items first, then their names; u64s keep the items aligned.
                let mut buf = vec![0u64; (size as usize).div_ceil(8) + 1];
                let items = buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
                if PdhGetFormattedCounterArrayW(c, PDH_FMT_LARGE, &mut size, &mut count, items) == 0 {
                    let mut m: HashMap<u32, u64> = HashMap::new();
                    for item in std::slice::from_raw_parts(items, count as usize) {
                        if item.FmtValue.CStatus != 0 || item.szName.is_null() {
                            continue;
                        }
                        let len = (0..).take_while(|&i| *item.szName.add(i) != 0).count();
                        let name = String::from_utf16_lossy(std::slice::from_raw_parts(item.szName, len));
                        if let Some(pid) = pid_of_instance(&name) {
                            *m.entry(pid).or_default() += item.FmtValue.Anonymous.largeValue.max(0) as u64;
                        }
                    }
                    out = Some(m);
                }
            }
        }
        PdhCloseQuery(q);
        out
    }
}

#[cfg(not(windows))]
fn vram_by_pid() -> Option<HashMap<u32, u64>> {
    None
}

#[derive(Default)]
struct State {
    found: Vec<Rival>,
    /// "Leave it open": not asked again while that process lives.
    dismissed: HashSet<u32>,
    /// "Never ask again" (saved in app.toml), by [`Rival::key`].
    never: HashSet<String>,
    /// Already logged, so each process is announced once.
    announced: HashSet<u32>,
    /// A rival appeared that the user hasn't seen yet: open the question.
    unseen: bool,
}

pub struct Rivals {
    state: Mutex<State>,
    poke: (Mutex<bool>, Condvar),
    /// Fires after every scan (the translation waits on it).
    pub changed: tokio::sync::Notify,
}

impl Rivals {
    pub fn new() -> Arc<Self> {
        Arc::new(Self { state: Mutex::new(State::default()), poke: (Mutex::new(false), Condvar::new()), changed: tokio::sync::Notify::new() })
    }

    pub fn set_never(&self, keys: &[String]) {
        self.state.lock().unwrap().never = keys.iter().map(|k| k.to_lowercase()).collect();
        self.rescan();
    }

    /// Scan in the background from now on.
    pub fn start(self: &Arc<Self>, log: Activity) {
        let me = self.clone();
        std::thread::Builder::new()
            .name("rivals".into())
            .spawn(move || {
                let Ok(mut sys) = sysinfo::System::new() else { return };
                let my_pid = std::process::id();
                loop {
                    me.scan(&mut sys, my_pid, &log);
                    let (lock, cv) = &me.poke;
                    let mut poked = lock.lock().unwrap();
                    if !*poked {
                        poked = cv.wait_timeout(poked, SCAN_EVERY).unwrap().0;
                    }
                    *poked = false;
                }
            })
            .ok();
    }

    fn scan(&self, sys: &mut sysinfo::System, my_pid: u32, log: &Activity) {
        use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, UpdateKind};
        sys.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing().with_memory().with_exe(UpdateKind::OnlyIfNotSet),
        );
        let procs: Vec<Proc> = sys
            .processes()
            .values()
            .map(|p| Proc {
                pid: p.pid().as_u32(),
                parent: p.parent().map(|x| x.as_u32()),
                name: p.name().to_string_lossy().into_owned(),
                exe: p.exe().map(|e| e.display().to_string()).unwrap_or_default(),
                ram: p.memory(),
            })
            .collect();
        let vram = vram_by_pid();
        let mut new = Vec::new();
        {
            let mut s = self.state.lock().unwrap();
            let found = classify(&procs, vram.as_ref(), my_pid, &s.never);
            let alive: HashSet<u32> = found.iter().map(|r| r.pid).collect();
            s.dismissed.retain(|p| alive.contains(p));
            s.announced.retain(|p| alive.contains(p));
            for r in &found {
                if s.announced.insert(r.pid) && !s.dismissed.contains(&r.pid) {
                    new.push(r.clone());
                }
            }
            if !new.is_empty() {
                s.unseen = true;
            }
            s.found = found;
        }
        for r in &new {
            let by = r.parent.as_ref().map(|p| format!(", abierta por {}", p.name)).unwrap_or_default();
            log.warn(
                Source::App,
                format!(
                    "Otra IA está usando la GPU: {} (PID {}, {}{by}). Mientras siga abierta, la traducción va mucho más lenta; puedes cerrarla desde Colomboracle.",
                    r.name,
                    r.pid,
                    r.usage()
                ),
            );
        }
        self.changed.notify_waiters();
        log.wake();
    }

    /// Scan again right away (after closing something, or a setting changed).
    pub fn rescan(&self) {
        let (lock, cv) = &self.poke;
        *lock.lock().unwrap() = true;
        cv.notify_one();
    }

    /// Rivals still waiting for an answer (not left open, not "never ask").
    pub fn pending(&self) -> Vec<Rival> {
        let s = self.state.lock().unwrap();
        s.found.iter().filter(|r| !s.dismissed.contains(&r.pid)).cloned().collect()
    }

    /// True once per newly found rival: time to ask.
    pub fn take_unseen(&self) -> bool {
        std::mem::take(&mut self.state.lock().unwrap().unseen)
    }

    /// "Leave it open" for this process.
    pub fn dismiss(&self, pid: u32) {
        self.state.lock().unwrap().dismissed.insert(pid);
        self.changed.notify_waiters();
    }

    /// "Never ask again" about this program; the caller saves the key in the config.
    pub fn never_ask(&self, r: &Rival) {
        let mut s = self.state.lock().unwrap();
        s.never.insert(r.key());
        s.found.retain(|x| x.key() != r.key());
        drop(s);
        self.changed.notify_waiters();
    }

    /// End the process (and first the program that started it, so it can't restart it).
    pub fn close(&self, r: &Rival, with_parent: bool) -> Result<(), String> {
        let mut targets = Vec::new();
        if with_parent {
            if let Some(p) = &r.parent {
                targets.push((p.pid, p.name.clone()));
            }
        }
        targets.push((r.pid, r.name.clone()));
        let pids: Vec<sysinfo::Pid> = targets.iter().map(|(p, _)| sysinfo::Pid::from_u32(*p)).collect();
        let mut sys = sysinfo::System::new().map_err(|e| e.to_string())?;
        sys.refresh_processes(sysinfo::ProcessesToUpdate::Some(&pids), true);
        let mut failed = Vec::new();
        for (pid, name) in &targets {
            match sys.process(sysinfo::Pid::from_u32(*pid)) {
                // Same PID but another program: the original already ended.
                Some(p) if p.name().to_string_lossy().eq_ignore_ascii_case(name) => {
                    if !p.kill() {
                        failed.push(name.clone());
                    }
                }
                _ => {}
            }
        }
        self.rescan();
        if failed.is_empty() {
            Ok(())
        } else {
            Err(format!("Windows no dejó cerrar {} (¿se ejecuta como administrador?)", failed.join(" ni ")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(pid: u32, parent: Option<u32>, name: &str, ram_gb: u64) -> Proc {
        Proc { pid, parent, name: name.into(), exe: format!(r"C:\x\{name}"), ram: ram_gb * GIB }
    }

    #[test]
    fn reads_pid_from_gpu_counter_instance() {
        assert_eq!(pid_of_instance("pid_20656_luid_0x00000000_0x00012457_phys_0"), Some(20656));
        assert_eq!(pid_of_instance("_Total"), None);
    }

    #[test]
    fn flags_other_ai_but_not_our_own_engines() {
        let me = 100;
        let procs = vec![
            p(1, None, "explorer.exe", 0),
            p(me, Some(1), "Colomboracle.exe", 0),
            p(101, Some(me), "llama-server.exe", 12), // ours
            p(200, Some(1), "kalesa-estacion.exe", 0),
            p(201, Some(200), "llama-server.exe", 5), // Kalesa's
            p(300, Some(1), "ollama.exe", 0),         // idle Ollama
            p(400, Some(1), "chrome.exe", 1),
            p(500, Some(1), "game.exe", 3),
        ];
        let vram: HashMap<u32, u64> =
            [(101, 6 * GIB), (201, 6 * GIB), (300, GIB / 10), (400, GIB), (500, 5 * GIB)].into_iter().collect();
        let found = classify(&procs, Some(&vram), me, &HashSet::new());
        let pids: Vec<u32> = found.iter().map(|r| r.pid).collect();
        assert_eq!(pids, vec![201, 500], "Kalesa's server and the heavy unknown program, biggest first");
        assert_eq!(found[0].parent, Some(Owner { pid: 200, name: "kalesa-estacion.exe".into() }));
        assert_eq!(found[1].parent, None, "started from Explorer: nothing to close with it");
    }

    #[test]
    fn never_ask_and_no_gpu_counters() {
        let procs = vec![p(1, None, "explorer.exe", 0), p(7, Some(1), "ollama.exe", 9), p(8, Some(1), "game.exe", 9)];
        let found = classify(&procs, None, 999, &HashSet::new());
        assert_eq!(found.iter().map(|r| r.pid).collect::<Vec<_>>(), vec![7], "without counters only known AI, by RAM");
        let never: HashSet<String> = [found[0].key()].into_iter().collect();
        assert!(classify(&procs, None, 999, &never).is_empty());
    }
}
