use chrono::{DateTime, Datelike, FixedOffset, Local};
use rustc_hash::FxHashMap;
use std::collections::HashMap;
use std::fs;
use std::mem;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use typst::diag::{FileError, FileResult, StrResult};
use typst::foundations::{Bytes, Datetime, Dict, Duration};
use typst::syntax::{FileId, Lines, RootedPath, Source, VirtualPath, VirtualRoot};
use typst::text::{Font, FontBook};
use typst::utils::LazyHash;
use typst::{Library, LibraryExt, World};
use typst_kit::{
    fonts::{self, FontStore},
    packages::{FsPackages, SystemPackages, UniversePackages},
};

use crate::{FileData, Input};

/// A world that provides access to the operating system.
pub struct SystemWorld {
    /// The working directory.
    workdir: Option<PathBuf>,
    /// The root relative to which absolute paths are resolved.
    root: PathBuf,
    /// The input path.
    main: FileId,
    /// Reusable file id for in-memory (bytes) inputs.
    bytes_main: Option<FileId>,
    /// Typst's standard library.
    library: LazyHash<Library>,
    /// Locations of and storage for lazily loaded fonts.
    fonts: Arc<FontStore>,
    /// Maps file ids to source files and buffers.
    slots: Mutex<FxHashMap<FileId, FileSlot>>,
    /// Holds information about where packages are stored.
    packages: SystemPackages,
    /// The current datetime if requested. This is stored here to ensure it is
    /// always the same within one compilation. Reset between compilations.
    now: OnceLock<DateTime<Local>>,
    cache_max_age: u32,
}

impl World for SystemWorld {
    fn library(&self) -> &LazyHash<Library> {
        &self.library
    }

    fn book(&self) -> &LazyHash<FontBook> {
        self.fonts.book()
    }

    fn main(&self) -> FileId {
        self.main
    }

    fn source(&self, id: FileId) -> FileResult<Source> {
        self.slot(id, |slot| slot.source(&self.root, &self.packages))
    }

    fn file(&self, id: FileId) -> FileResult<Bytes> {
        self.slot(id, |slot| slot.file(&self.root, &self.packages))
    }

    fn font(&self, index: usize) -> Option<Font> {
        self.fonts.font(index)
    }

    fn today(&self, offset: Option<Duration>) -> Option<Datetime> {
        let now = self.now.get_or_init(chrono::Local::now);

        let now = match offset {
            None => now.fixed_offset(),
            Some(offset) => {
                let seconds = offset.seconds().trunc();
                if !seconds.is_finite()
                    || seconds < f64::from(i32::MIN)
                    || seconds > f64::from(i32::MAX)
                {
                    return None;
                }
                now.with_timezone(&FixedOffset::east_opt(seconds as i32)?)
            }
        };

        Datetime::from_ymd(
            now.year(),
            now.month().try_into().ok()?,
            now.day().try_into().ok()?,
        )
    }
}

impl SystemWorld {
    pub fn builder(root: PathBuf, input: Input) -> SystemWorldBuilder {
        SystemWorldBuilder::new(root, input)
    }

    /// Update the primary input for the world, reusing the existing
    /// [`SystemWorld`] configuration (fonts, packages, etc.).
    pub fn set_input(&mut self, input: Input) -> StrResult<()> {
        self.reset();
        match input {
            Input::Path(path) => self.configure_path_input(path),
            Input::Bytes(bytes) => self.configure_bytes_input(bytes),
            Input::Files(files) => self.configure_files_input(files),
        }
    }

    /// Reset the compilation state in preparation of a new compilation.
    pub fn reset(&mut self) {
        let mut slots = self.slots.lock().unwrap();
        for slot in slots.values_mut() {
            slot.reset();
        }
        // Reset the datetime for each compilation
        self.now.take();
    }

    /// Paths of the project files accessed since the last reset. Package
    /// files are skipped, as they are immutable.
    pub fn dependencies(&self) -> Vec<PathBuf> {
        let slots = self.slots.lock().unwrap();
        slots
            .values()
            .filter(|slot| slot.source.accessed || slot.file.accessed)
            .filter(|slot| matches!(slot.id.root(), VirtualRoot::Project))
            .filter_map(|slot| slot.id.vpath().realize(&self.root).ok())
            .collect()
    }

    pub(crate) fn set_now(&mut self, now: DateTime<Local>) {
        self.now.take();
        let _ = self.now.set(now);
    }

    /// Update the sys_inputs for the world.
    pub fn set_inputs(&mut self, inputs: Dict) {
        self.library = LazyHash::new(
            Library::builder()
                .with_features(vec![typst::Feature::Html].into_iter().collect())
                .with_inputs(inputs)
                .build(),
        );
    }

    /// Access the canonical slot for the given file id.
    fn slot<F, T>(&self, id: FileId, f: F) -> T
    where
        F: FnOnce(&mut FileSlot) -> T,
    {
        let mut map = self.slots.lock().unwrap();
        f(map.entry(id).or_insert_with(|| FileSlot::new(id)))
    }

    /// The root relative to which absolute paths are resolved.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Update the root path for the world.
    pub fn set_root(&mut self, root: PathBuf) -> StrResult<()> {
        self.root = root
            .canonicalize()
            .map_err(|err| format!("Failed to canonicalize root: {}", err))?;
        self.reset();
        Ok(())
    }

    /// The current working directory.
    pub fn workdir(&self) -> &Path {
        self.workdir.as_deref().unwrap_or(Path::new("."))
    }

    /// Lookup a source file by id.
    #[track_caller]
    pub fn lookup(&self, id: FileId) -> Lines<String> {
        self.slot(id, |slot| {
            if let Some(source) = slot.source.get() {
                let source = source.as_ref().expect("file is not valid");
                source.lines().clone()
            } else if let Some(bytes) = slot.file.get() {
                let bytes = bytes.as_ref().expect("file is not valid");
                Lines::new(
                    decode_utf8(bytes.as_slice())
                        .expect("file is not valid utf-8")
                        .to_string(),
                )
            } else {
                panic!("file id does not point to any source file");
            }
        })
    }
}

fn determine_main_filename(files: &HashMap<String, FileData>) -> StrResult<&str> {
    if files.is_empty() {
        return Err("Files input cannot be empty".into());
    }
    if files.contains_key("main") {
        Ok("main")
    } else if files.contains_key("main.typ") {
        Ok("main.typ")
    } else if files.len() == 1 {
        Ok(files.keys().next().unwrap())
    } else {
        Err(
            "Could not determine main file: use 'main' or 'main.typ' as key, or pass a single file"
                .into(),
        )
    }
}

fn process_files_into_slots(
    files: &HashMap<String, FileData>,
    main_filename: &str,
    slots: &mut FxHashMap<FileId, FileSlot>,
) -> StrResult<FileId> {
    let mut main_file_id = None;

    for (filename, file_data) in files.iter() {
        let bytes = match file_data {
            FileData::Bytes(b) => b.clone(),
            FileData::Path(path) => {
                let path = path.canonicalize().map_err(|err| {
                    format!("Failed to canonicalize path for {}: {}", filename, err)
                })?;
                std::fs::read(&path)
                    .map_err(|err| format!("Failed to read file {}: {}", filename, err))?
            }
        };

        let vpath = VirtualPath::new(format!("/{}", filename)).map_err(|err| err.to_string())?;
        let file_id = project_file_id(vpath);

        let slot = FileSlot::from_inline_bytes(file_id, bytes).map_err(|err| err.to_string())?;
        slots.insert(file_id, slot);

        if filename == main_filename {
            main_file_id = Some(file_id);
        }
    }

    main_file_id.ok_or_else(|| "Could not determine main file".into())
}

fn project_file_id(vpath: VirtualPath) -> FileId {
    RootedPath::new(VirtualRoot::Project, vpath).intern()
}

fn unique_project_file_id(vpath: VirtualPath) -> FileId {
    FileId::unique(RootedPath::new(VirtualRoot::Project, vpath))
}

fn default_font_store() -> FontStore {
    let mut store = FontStore::new();
    store.extend(fonts::system());
    store.extend(fonts::embedded());
    store
}

fn system_packages(
    package_path: Option<PathBuf>,
    package_cache_path: Option<PathBuf>,
) -> SystemPackages {
    SystemPackages::from_parts(
        package_path
            .map(FsPackages::new)
            .or_else(FsPackages::system_data),
        package_cache_path
            .map(FsPackages::new)
            .or_else(FsPackages::system_cache),
        UniversePackages::new(crate::download::downloader()),
    )
}

pub struct SystemWorldBuilder {
    root: PathBuf,
    input: Input,
    fonts: Option<Arc<FontStore>>,
    inputs: Dict,
    package_path: Option<PathBuf>,
    package_cache_path: Option<PathBuf>,
    cache_max_age: u32,
}

impl SystemWorldBuilder {
    pub fn new(root: PathBuf, input: Input) -> Self {
        Self {
            root,
            input,
            fonts: None,
            inputs: Dict::default(),
            package_path: None,
            package_cache_path: None,
            cache_max_age: 10,
        }
    }

    pub fn package_path(mut self, package_path: Option<PathBuf>) -> Self {
        self.package_path = package_path;
        self
    }

    pub fn package_cache_path(mut self, package_cache_path: Option<PathBuf>) -> Self {
        self.package_cache_path = package_cache_path;
        self
    }

    pub fn cache_max_age(mut self, cache_max_age: u32) -> Self {
        self.cache_max_age = cache_max_age;
        self
    }

    pub fn fonts(mut self, fonts: Option<Arc<FontStore>>) -> Self {
        self.fonts = fonts;
        self
    }

    pub fn inputs(mut self, inputs: Dict) -> Self {
        self.inputs = inputs;
        self
    }

    pub fn build(self) -> StrResult<SystemWorld> {
        let fonts = match self.fonts {
            Some(fonts) => fonts,
            None => Arc::new(default_font_store()),
        };
        let packages = system_packages(self.package_path, self.package_cache_path);

        let mut slots = FxHashMap::default();
        let mut bytes_main = None;

        let main = match self.input {
            Input::Path(path) => {
                // Resolve the virtual path of the main file within the project root.
                let path = path
                    .canonicalize()
                    .map_err(|err| format!("Failed to canonicalize path: {}", err))?;
                let vpath = VirtualPath::virtualize(&self.root, &path)
                    .map_err(|_| "input file must be contained in project root")?;
                project_file_id(vpath)
            }
            Input::Bytes(bytes) => {
                // Fake file ID
                let file_id = unique_project_file_id(
                    VirtualPath::new("__typst_py_bytes__.typ")
                        .expect("bytes virtual path must be valid"),
                );
                let mut file_slot = FileSlot::new(file_id);
                file_slot
                    .source
                    .init(Source::new(file_id, decode_utf8(&bytes)?.to_string()));
                file_slot.file.init(Bytes::new(bytes));
                slots.insert(file_id, file_slot);
                bytes_main = Some(file_id);
                file_id
            }
            Input::Files(files) => {
                let main_filename = determine_main_filename(&files)?;
                process_files_into_slots(&files, main_filename, &mut slots)?
            }
        };
        let world = SystemWorld {
            workdir: std::env::current_dir().ok(),
            root: self.root,
            main,
            bytes_main,
            library: LazyHash::new(
                Library::builder()
                    .with_features(vec![typst::Feature::Html].into_iter().collect())
                    .with_inputs(self.inputs)
                    .build(),
            ),
            fonts,
            slots: Mutex::new(slots),
            packages,
            now: OnceLock::new(),
            cache_max_age: self.cache_max_age,
        };
        Ok(world)
    }
}

/// Holds canonical data for all paths pointing to the same entity.
///
/// Both fields can be populated if the file is both imported and read().
struct FileSlot {
    /// The slot's canonical file id.
    id: FileId,
    /// The lazily loaded and incrementally updated source file.
    source: SlotCell<Source>,
    /// The lazily loaded raw byte buffer.
    file: SlotCell<Bytes>,
}

impl FileSlot {
    /// Create a new path slot.
    fn new(id: FileId) -> Self {
        Self {
            id,
            file: SlotCell::new(),
            source: SlotCell::new(),
        }
    }

    /// Create a slot backed by explicitly provided bytes.
    fn from_inline_bytes(id: FileId, bytes: Vec<u8>) -> FileResult<Self> {
        let mut slot = FileSlot::new(id);
        slot.source
            .init(Source::new(id, decode_utf8(&bytes)?.to_string()));
        slot.file.init(Bytes::new(bytes));
        Ok(slot)
    }

    /// Marks the file as not yet accessed in preparation of the next
    /// compilation.
    fn reset(&mut self) {
        self.source.reset();
        self.file.reset();
    }

    fn source(&mut self, project_root: &Path, packages: &SystemPackages) -> FileResult<Source> {
        self.source.get_or_init(
            || read(self.id, project_root, packages),
            |data, prev| {
                let text = decode_utf8(&data)?;
                if let Some(mut prev) = prev {
                    prev.replace(text);
                    Ok(prev)
                } else {
                    Ok(Source::new(self.id, text.into()))
                }
            },
        )
    }

    /// Retrieve the file's bytes.
    fn file(&mut self, project_root: &Path, packages: &SystemPackages) -> FileResult<Bytes> {
        self.file.get_or_init(
            || read(self.id, project_root, packages),
            |data, _| Ok(Bytes::new(data)),
        )
    }
}

impl SystemWorld {
    fn configure_path_input(&mut self, path: PathBuf) -> StrResult<()> {
        let path = path
            .canonicalize()
            .map_err(|err| format!("Failed to canonicalize path: {}", err))?;
        let vpath = VirtualPath::virtualize(&self.root, &path)
            .map_err(|_| "input file must be contained in project root")?;
        self.main = project_file_id(vpath);
        Ok(())
    }

    fn configure_bytes_input(&mut self, bytes: Vec<u8>) -> StrResult<()> {
        let id = if let Some(id) = self.bytes_main {
            id
        } else {
            let id = unique_project_file_id(
                VirtualPath::new("__typst_py_bytes__.typ")
                    .expect("bytes virtual path must be valid"),
            );
            self.bytes_main = Some(id);
            id
        };

        let slot = FileSlot::from_inline_bytes(id, bytes).map_err(|err| err.to_string())?;
        self.main = id;
        self.slots.lock().unwrap().insert(id, slot);
        Ok(())
    }

    fn configure_files_input(&mut self, files: HashMap<String, FileData>) -> StrResult<()> {
        let main_filename = determine_main_filename(&files)?;

        let mut slots = self.slots.lock().unwrap();
        let main_file_id = process_files_into_slots(&files, main_filename, &mut slots)?;
        drop(slots);

        self.main = main_file_id;
        Ok(())
    }

    pub(crate) fn cache_max_age(&self) -> usize {
        self.cache_max_age as usize
    }
}
/// The path of the slot on the system.
fn system_path(root: &Path, id: FileId, packages: &SystemPackages) -> FileResult<PathBuf> {
    // Determine the root path relative to which the file path
    // will be resolved.
    let package_root;
    let root = match id.root() {
        VirtualRoot::Project => root,
        VirtualRoot::Package(spec) => {
            package_root = packages.obtain(spec)?;
            package_root.path()
        }
    };

    // Join the path to the root. If it tries to escape, deny
    // access. Note: It can still escape via symlinks.
    id.vpath().realize(root).map_err(Into::into)
}

/// Lazily processes data for a file.
struct SlotCell<T> {
    /// The processed data.
    data: Option<FileResult<T>>,
    /// A hash of the raw file contents / access error.
    fingerprint: u128,
    /// Whether the slot has been accessed in the current compilation.
    accessed: bool,
}

impl<T: Clone> SlotCell<T> {
    /// Creates a new, empty cell.
    fn new() -> Self {
        Self {
            data: None,
            fingerprint: 0,
            accessed: false,
        }
    }

    /// Marks the cell as not yet accessed in preparation of the next
    /// compilation.
    fn reset(&mut self) {
        self.accessed = false;
    }

    /// Gets the contents of the cell.
    fn get(&self) -> Option<&FileResult<T>> {
        self.data.as_ref()
    }

    fn init(&mut self, data: T) {
        self.data = Some(Ok(data));
        self.accessed = true;
    }

    /// Gets the contents of the cell or initialize them.
    fn get_or_init(
        &mut self,
        load: impl FnOnce() -> FileResult<Vec<u8>>,
        f: impl FnOnce(Vec<u8>, Option<T>) -> FileResult<T>,
    ) -> FileResult<T> {
        // If we accessed the file already in this compilation, retrieve it.
        if mem::replace(&mut self.accessed, true)
            && let Some(data) = &self.data
        {
            return data.clone();
        }

        // Read and hash the file.
        let result = load();
        let fingerprint = typst::utils::hash128(&result);

        // If the file contents didn't change, yield the old processed data.
        if mem::replace(&mut self.fingerprint, fingerprint) == fingerprint
            && let Some(data) = &self.data
        {
            return data.clone();
        }

        let prev = self.data.take().and_then(Result::ok);
        let value = result.and_then(|data| f(data, prev));
        self.data = Some(value.clone());

        value
    }
}

fn read(id: FileId, project_root: &Path, packages: &SystemPackages) -> FileResult<Vec<u8>> {
    read_from_disk(&system_path(project_root, id, packages)?)
}

fn read_from_disk(path: &Path) -> FileResult<Vec<u8>> {
    let f = |e| FileError::from_io(e, path);
    if fs::metadata(path).map_err(f)?.is_dir() {
        Err(FileError::IsDirectory)
    } else {
        fs::read(path).map_err(f)
    }
}

/// Decode UTF-8 with an optional BOM.
fn decode_utf8(buf: &[u8]) -> FileResult<&str> {
    // Remove UTF-8 BOM.
    Ok(std::str::from_utf8(
        buf.strip_prefix(b"\xef\xbb\xbf").unwrap_or(buf),
    )?)
}
