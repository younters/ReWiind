use std::{
    cell::RefCell,
    ffi::OsString,
    fs::{self, File},
    io::BufWriter,
    path::{Component, Path, PathBuf},
    rc::Rc,
};

use crate::rendering::{Command, Sink, stream::Writer};

pub fn path(name: OsString) -> Result<PathBuf, String> {
    let name = PathBuf::from(name);
    if name.file_name().is_none()
        || name
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err("--record-render expects a relative stream name under target/".into());
    }
    Ok(if name.starts_with("target") {
        name
    } else {
        Path::new("target").join(name)
    })
}

pub type FileWriter = Writer<BufWriter<File>>;

pub fn open(path: &Path) -> Result<FileWriter, String> {
    // Reject an existing destination so recordings cannot be accidentally overwritten.
    fs::create_dir_all(path.parent().unwrap_or(Path::new("target"))).map_err(|e| e.to_string())?;
    let root = Path::new("target")
        .canonicalize()
        .map_err(|e| e.to_string())?;
    let parent = path
        .parent()
        .ok_or("missing recording directory")?
        .canonicalize()
        .map_err(|e| e.to_string())?;
    if !parent.starts_with(root) {
        return Err("recording path resolves outside target/".into());
    }
    let path = parent.join(path.file_name().ok_or("missing recording filename")?);
    File::create_new(path)
        .and_then(|file| Writer::new(BufWriter::new(file)))
        .map_err(|e| e.to_string())
}

#[derive(Clone)]
pub struct Recorder(Rc<RefCell<Result<FileWriter, String>>>);

impl Recorder {
    pub fn new(path: &Path) -> Result<Self, String> {
        Ok(Self(Rc::new(RefCell::new(Ok(open(path)?)))))
    }

    #[cfg(feature = "window-shell")]
    pub fn reset(&self) {
        self.clone().submit(Command::Reset);
    }

    pub fn finish(&self) -> Result<(), String> {
        match &mut *self.0.borrow_mut() {
            Ok(writer) => writer.flush().map_err(|e| e.to_string()),
            Err(error) => Err(error.clone()),
        }
    }
}

impl Sink for Recorder {
    fn submit(&mut self, mut command: Command) {
        let mut writer = self.0.borrow_mut();
        if let Ok(stream) = &mut *writer
            && let Err(error) = stream.push(&mut command)
        {
            *writer = Err(error.to_string());
        }
    }
}
