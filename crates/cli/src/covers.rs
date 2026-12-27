//! Tile pictures for the games without a GameCube banner (spec 07, tile contents): the picture on
//! the game's own disc, else its cover from gametdb.com. Only a game's code is sent. Each cover
//! is asked for once and kept in `covers` under the library's root.
use alchemii_disc::{Disc, icon};
use alchemii_gui_rune::{
    cover,
    lettering::Letters,
    menu::{TilePicture, title},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, mpsc},
    time::Duration,
};

/// The language of the menu's names too (IPL.LNG order).
const ENGLISH: u8 = 1;
/// How long "there is no such cover" holds.
const ASK_AGAIN: Duration = Duration::from_secs(30 * 24 * 60 * 60);

pub(crate) struct Covers {
    directory: PathBuf,
    pictures: BTreeMap<String, Arc<TilePicture>>,
    asked: BTreeSet<String>,
    send: mpsc::Sender<(String, TilePicture)>,
    receive: mpsc::Receiver<(String, TilePicture)>,
}

impl Covers {
    pub fn new(root: &Path) -> Self {
        let (send, receive) = mpsc::channel();
        Covers {
            directory: root.join("covers"),
            pictures: BTreeMap::new(),
            asked: BTreeSet::new(),
            send,
            receive,
        }
    }

    pub fn get(&self, code: &str) -> Option<Arc<TilePicture>> {
        self.pictures.get(code).cloned()
    }

    /// Finds the pictures of the games (code and disc) not asked for yet, one after another in
    /// the background.
    pub fn want<'a>(&mut self, games: impl Iterator<Item = (&'a str, &'a Path)>) {
        let new: Vec<(String, PathBuf)> = games
            .filter(|(code, _)| self.asked.insert((*code).to_owned()))
            .map(|(code, source)| (code.to_owned(), source.to_owned()))
            .collect();
        if new.is_empty() {
            return;
        }
        let (directory, send) = (self.directory.clone(), self.send.clone());
        std::thread::spawn(move || {
            let mut online = true;
            for (code, source) in new {
                let own = Disc::open(&source)
                    .ok()
                    .and_then(|mut disc| icon::read(&mut disc, ENGLISH, &Letters))
                    .and_then(|icon| {
                        let (frame, still) = icon.still(cover::SIZE)?;
                        let icon = icon.moves().then_some((icon, frame));
                        Some(TilePicture { still, icon })
                    });
                if let Some(picture) = own {
                    if send.send((code, picture)).is_err() {
                        return;
                    }
                    continue;
                }
                if !usable(&code) {
                    continue;
                }
                let face = match load(&directory, &code, online) {
                    Ok(Some(png)) => cover::face(&png),
                    Ok(None) => continue,
                    Err(error) => {
                        // Without a connection the kept ones still show; the next start asks.
                        online = false;
                        Err(error.to_string())
                    }
                };
                match face {
                    Ok(still) => {
                        if send
                            .send((code, TilePicture { still, icon: None }))
                            .is_err()
                        {
                            return;
                        }
                    }
                    Err(error) => eprintln!("cover of {code}: {error}"),
                }
            }
        });
    }

    /// Whether new pictures came in.
    pub fn poll(&mut self) -> bool {
        let before = self.pictures.len();
        self.pictures.extend(
            self.receive
                .try_iter()
                .map(|(code, picture)| (code, Arc::new(picture))),
        );
        self.pictures.len() != before
    }
}

/// Reads a Wii title's banner and sound in the background.
pub(crate) fn title(source: PathBuf) -> Option<mpsc::Receiver<title::Title>> {
    let (send, receive) = mpsc::channel();
    let read = move || {
        let title = Disc::open(&source)
            .ok()
            .and_then(|mut disc| icon::Banner::read(&mut disc, ENGLISH, &Letters))
            .and_then(|banner| {
                let (_, still) = banner.picture.still(title::SIZE)?;
                let moves = banner.picture.moves();
                Some(title::Title {
                    picture: TilePicture {
                        still,
                        icon: moves.then_some((banner.picture, 0.)),
                    },
                    sound: banner.sound,
                })
            });
        if let Some(title) = title {
            // The page may have closed already.
            let _ = send.send(title);
        }
    };
    std::thread::Builder::new()
        .name("banner".into())
        .spawn(read)
        .ok()?;
    Some(receive)
}

/// A game code as printed on discs: it becomes part of an address and a file name.
fn usable(code: &str) -> bool {
    matches!(code.len(), 4 | 6)
        && code
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
}

/// Where a cover may be: the game's own region first, sharp before small.
fn addresses(code: &str) -> Vec<String> {
    let own = match code.as_bytes()[3] {
        b'J' => "JA",
        b'D' => "DE",
        b'F' => "FR",
        b'S' => "ES",
        b'I' => "IT",
        b'K' => "KO",
        b'P' => "EN",
        _ => "US",
    };
    let mut regions = vec![own];
    regions.extend(["US", "EN"].into_iter().filter(|region| *region != own));
    regions
        .into_iter()
        .flat_map(|region| {
            ["coverfullHQ", "coverfull"]
                .map(|kind| format!("https://art.gametdb.com/wii/{kind}/{region}/{code}.png"))
        })
        .collect()
}

/// The kept cover, or a download. `None` when there is none; an empty file remembers that.
fn load(directory: &Path, code: &str, online: bool) -> io::Result<Option<Vec<u8>>> {
    let path = directory.join(format!("{code}.png"));
    if let Ok(bytes) = fs::read(&path) {
        if !bytes.is_empty() {
            return Ok(Some(bytes));
        }
        let age = path.metadata()?.modified()?.elapsed().unwrap_or_default();
        if age < ASK_AGAIN {
            return Ok(None);
        }
    }
    if !online {
        return Ok(None);
    }
    fs::create_dir_all(directory)?;
    let partial = path.with_extension("partial");
    for address in addresses(code) {
        // Every system Alchemii's menu runs on comes with curl.
        let output = Command::new("curl")
            .args(["--silent", "--show-error", "--proto", "=https"])
            .args(["--max-time", "30", "--max-filesize", "8000000"])
            .args(["--write-out", "%{http_code}", "--output"])
            .arg(&partial)
            .arg(&address)
            .stdin(Stdio::null())
            .output()?;
        if !output.status.success() {
            let _ = fs::remove_file(&partial);
            let error = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            return Err(io::Error::other(error));
        }
        match output.stdout.as_slice() {
            b"200" => {
                fs::rename(&partial, &path)?;
                return fs::read(&path).map(Some);
            }
            b"404" => {}
            status => {
                let _ = fs::remove_file(&partial);
                let status = String::from_utf8_lossy(status);
                return Err(io::Error::other(format!("gametdb.com answered {status}")));
            }
        }
    }
    let _ = fs::remove_file(&partial);
    fs::write(&path, [])?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_game_codes_are_sent_and_kept_covers_need_no_connection() {
        assert!(usable("RSPE01") && usable("WGOE"));
        for code in ["", "0001000157474f45", "../../", "rspe01", "RSP 01"] {
            assert!(!usable(code), "{code}");
        }
        assert!(addresses("RSPP01")[0].ends_with("/coverfullHQ/EN/RSPP01.png"));
        assert_eq!(addresses("RSPE01").len(), 4);

        let directory =
            std::env::temp_dir().join(format!("alchemii-covers-{}", std::process::id()));
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join("RSPE01.png"), b"kept").unwrap();
        fs::write(directory.join("WGOE.png"), b"").unwrap();
        let load = |code| load(&directory, code, false).unwrap();
        assert_eq!(load("RSPE01").as_deref(), Some(b"kept".as_slice()));
        assert!(load("WGOE").is_none() && load("GALE01").is_none());
        fs::remove_dir_all(&directory).unwrap();
    }
}
