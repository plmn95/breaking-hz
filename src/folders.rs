use std::ffi::{OsStr, OsString};
use std::io::{self, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::thread::{self, JoinHandle};

pub struct Entry {
    pub path: PathBuf,
    pub name: String,
    pub search_name: String,
    pub directory: bool,
}

impl Entry {
    pub fn label(&self) -> String {
        if self.directory {
            format!("[DIR] {}", self.name)
        } else {
            self.name.clone()
        }
    }
}

pub fn display(name: &OsStr) -> String {
    name.to_string_lossy().replace(
        |c: char| c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'),
        "�",
    )
}

pub struct Listing {
    pub folder: PathBuf,
    pub entries: Vec<Entry>,
    pub warning: &'static str,
    pub fallback: bool,
}

pub fn scan(folder: PathBuf) -> io::Result<Listing> {
    let mut entries = Vec::new();
    for item in std::fs::read_dir(&folder)? {
        let item = item?;
        let path = item.path();
        let kind = item.file_type()?;
        let kind = if kind.is_symlink() {
            let Ok(meta) = path.metadata() else { continue };
            meta.file_type()
        } else {
            kind
        };
        if kind.is_dir()
            || (kind.is_file()
                && path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("wav")))
        {
            let name = display(&item.file_name());
            entries.push(Entry {
                path,
                search_name: name.to_lowercase(),
                name,
                directory: kind.is_dir(),
            });
        }
    }
    entries.sort_by(|a, b| a.search_name.cmp(&b.search_name).then(a.path.cmp(&b.path)));
    Ok(Listing {
        folder,
        entries,
        warning: "",
        fallback: false,
    })
}

pub fn initial(explicit: Option<PathBuf>, state: Option<&Path>, cwd: &Path) -> io::Result<Listing> {
    let mut warning = "";
    if let Some(path) = &explicit {
        if let Ok(listing) = cwd.join(path).canonicalize().and_then(scan) {
            return Ok(listing);
        }
        warning = "Requested folder unavailable";
    }
    if let Some(path) = state {
        match std::fs::read(path) {
            Ok(bytes) => {
                let folder = PathBuf::from(OsString::from_vec(bytes));
                if folder.is_absolute()
                    && let Ok(mut listing) = scan(folder)
                {
                    listing.warning = warning;
                    return Ok(listing);
                }
                warning = if explicit.is_some() {
                    "Both folders unavailable"
                } else {
                    "Saved folder unavailable"
                };
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(_) => warning = "Cannot read saved folder",
        }
    }
    let mut listing = cwd.canonicalize().and_then(scan).or_else(|_| {
        warning = "Current folder unavailable";
        scan("/".into())
    })?;
    listing.fallback = !warning.is_empty();
    listing.warning = warning;
    Ok(listing)
}

pub fn remember(path: &Path, folder: &Path) -> io::Result<()> {
    crate::state::atomic_write(path, |file| file.write_all(folder.as_os_str().as_bytes()))
}

// Keep only the newest waiting job. Superseded workers may still be blocked
// in the filesystem, but their results can never reach the browser.
pub struct Jobs<T, const LIMIT: usize> {
    active: Vec<(bool, JoinHandle<io::Result<T>>)>,
    waiting: Option<Box<dyn FnOnce() -> io::Result<T> + Send>>,
}

impl<T: Send + 'static, const LIMIT: usize> Jobs<T, LIMIT> {
    pub fn new() -> Self {
        Self {
            active: vec![],
            waiting: None,
        }
    }

    #[cfg(test)]
    pub fn busy(&self) -> bool {
        !self.active.is_empty() || self.waiting.is_some()
    }

    pub fn pending(&self) -> bool {
        self.waiting.is_some() || self.active.iter().any(|(current, _)| *current)
    }

    pub fn cancel(&mut self) {
        self.waiting = None;
        for (current, _) in &mut self.active {
            *current = false;
        }
    }

    pub fn request(&mut self, job: impl FnOnce() -> io::Result<T> + Send + 'static) {
        self.cancel();
        self.waiting = Some(Box::new(job));
    }

    pub fn poll(&mut self) -> Option<io::Result<T>> {
        self.active
            .retain(|(current, handle)| *current || !handle.is_finished());
        if self.active.len() < LIMIT
            && let Some(job) = self.waiting.take()
        {
            match thread::Builder::new().spawn(job) {
                Ok(handle) => self.active.push((true, handle)),
                Err(error) => return Some(Err(error)),
            }
        }
        let index = self
            .active
            .iter()
            .position(|(current, handle)| *current && handle.is_finished())?;
        Some(
            self.active
                .swap_remove(index)
                .1
                .join()
                .unwrap_or_else(|_| Err(io::Error::other("Folder worker stopped"))),
        )
    }
}
