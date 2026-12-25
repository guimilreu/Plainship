//! Looks at the folders of apps, without changing anything. A small container
//! of our own does the reading, so it works when the app is stopped, and
//! whatever its image has. Nothing else of the server is in there.

use std::{sync::Arc, time::Duration};

use axum::body::Bytes;
use futures_util::{Stream, StreamExt, TryStreamExt, stream};
use serde::Serialize;
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore},
    time::timeout,
};

use crate::{
    apps::App,
    docker::{Folder, Helper},
    error::{Error, Result},
    programs::{Programs, session},
    proxy::IMAGE,
};
use bollard::container::LogOutput;

const ROOT: &str = "/files";
const MEMORY_MB: i64 = 128;
const MAX_PATH: usize = 4096;
const MAX_ENTRIES: usize = 2_000;
const MAX_LIST: usize = 4 * 1024 * 1024;
pub const MAX_TEXT: usize = 512 * 1024;
const MAX_LOOKS: usize = 4;
const MAX_DOWNLOADS: usize = 4;
const LOOK_TIMEOUT: Duration = Duration::from_secs(60);
/// Seconds that a container can stay, in case nothing else ends it.
const LIFETIME: &str = "21600";

/// Gets what to do, a directory, a name in it, and how many bytes to read. The
/// directory has to be exactly where it says, so no link on the way can lead
/// somewhere else. It begins with a line that says how large the file is.
const READ: &str = r#"
dir=$(printf '%b' "$2"; printf x)
dir=${dir%x}
name=$(printf '%b' "$3"; printf x)
name=${name%x}
enter() {
  cd -P "$1" 2>/dev/null || exit 3
  here=$(pwd -P; printf x)
  [ "$here" = "$2
x" ] || exit 3
}
enter "$dir" "$dir"
[ -L "./$name" ] && exit 4
[ -e "./$name" ] || exit 3
case $1 in
  list)
    [ -d "./$name" ] || exit 5
    enter "./$name" "$dir/$name"
    echo "ok 0"
    exec find . -mindepth 1 -maxdepth 1 -exec stat -c '//%f %s %Y %n' {} + ;;
  folder)
    [ -d "./$name" ] || exit 5
    echo "ok 0"
    exec tar -c -f - "./$name" ;;
  file)
    [ -f "./$name" ] || exit 5
    size=$(stat -c %s "./$name") || exit 3
    echo "ok $size"
    [ "$4" ] && [ "$size" -gt "$4" ] && size=$4
    exec head -c "$size" <"./$name" ;;
esac
"#;

#[derive(Clone)]
pub struct Files {
    programs: Programs,
    looks: Arc<Semaphore>,
    downloads: Arc<Semaphore>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Folder,
    File,
    /// Leads somewhere else, so it is not followed.
    Link,
    Other,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct Entry {
    /// For people. A name that is not text has some letters replaced.
    pub name: String,
    /// The whole path as it goes in an address, where every byte has a place.
    pub path: String,
    pub kind: Kind,
    pub size: u64,
    pub modified_at: i64,
}

#[derive(Debug, Serialize)]
pub struct Listing {
    pub entries: Vec<Entry>,
    /// Whether there are more than the ones here.
    pub truncated: bool,
}

#[derive(Debug, Serialize)]
pub struct Text {
    /// Nothing when it is not text.
    pub text: Option<String>,
    pub size: u64,
    pub truncated: bool,
}

pub struct Download {
    /// How many bytes, when that is known before.
    pub size: Option<u64>,
    pub name: Vec<u8>,
    pub content: Content,
}

type Content = std::pin::Pin<Box<dyn Stream<Item = Result<Bytes>> + Send>>;

/// A path inside of a folder that an app keeps.
#[derive(Debug, PartialEq)]
struct Place {
    dir: Vec<u8>,
    name: Vec<u8>,
}

impl Files {
    pub fn new(programs: Programs) -> Self {
        Self {
            programs,
            looks: Arc::new(Semaphore::new(MAX_LOOKS)),
            downloads: Arc::new(Semaphore::new(MAX_DOWNLOADS)),
        }
    }

    pub async fn list(&self, app: &App, path: &[u8]) -> Result<Listing> {
        let slot = self.look().await?;
        let look = async {
            let (_, mut content) = self.read(app, path, "list", None, slot).await?;
            let mut list = Vec::new();
            while let Some(chunk) = content.next().await {
                // One that goes away in the middle is only missing.
                let Ok(chunk) = chunk else { break };
                list.extend(chunk);
                if list.len() > MAX_LIST {
                    break;
                }
            }
            Ok(parse_list(path, &list))
        };
        timeout(LOOK_TIMEOUT, look).await.map_err(|_| slow())?
    }

    /// The beginning of a file, if it is text.
    pub async fn text(&self, app: &App, path: &[u8]) -> Result<Text> {
        let slot = self.look().await?;
        let look = async {
            let (size, content) = self.read(app, path, "file", Some(MAX_TEXT), slot).await?;
            let content: Vec<Bytes> = content.try_collect().await?;
            let content = content.concat();
            let truncated = size > content.len() as u64;
            Ok(Text {
                text: as_text(content, truncated),
                size,
                truncated,
            })
        };
        timeout(LOOK_TIMEOUT, look).await.map_err(|_| slow())?
    }

    pub async fn file(&self, app: &App, path: &[u8]) -> Result<Download> {
        let slot = self.download()?;
        let (size, content) = self.read(app, path, "file", None, slot).await?;
        Ok(Download {
            size: Some(size),
            name: name_of(path).to_vec(),
            content,
        })
    }

    /// A folder and everything in it, as a tar.
    pub async fn folder(&self, app: &App, path: &[u8]) -> Result<Download> {
        let slot = self.download()?;
        let (_, content) = self.read(app, path, "folder", None, slot).await?;
        Ok(Download {
            size: None,
            name: name_of(path).to_vec(),
            content,
        })
    }

    async fn look(&self) -> Result<OwnedSemaphorePermit> {
        let slot = self.looks.clone().acquire_owned();
        let slot = timeout(LOOK_TIMEOUT, slot).await.map_err(|_| slow())?;
        slot.map_err(|err| Error::Internal(err.to_string()))
    }

    fn download(&self) -> Result<OwnedSemaphorePermit> {
        self.downloads.clone().try_acquire_owned().map_err(|_| {
            Error::Conflict(format!(
                "There are {MAX_DOWNLOADS} downloads already. Wait until one of them ends."
            ))
        })
    }

    async fn read(
        &self,
        app: &App,
        path: &[u8],
        action: &str,
        limit: Option<usize>,
        slot: OwnedSemaphorePermit,
    ) -> Result<(u64, Content)> {
        let Programs { engine, apps, .. } = &self.programs;
        apps.wait_until_ready().await?;
        let folders = apps.folders(app.id).await?;
        let place = Place::new(path, &folders)?;
        for folder in &folders {
            if !engine.has_volume(&folder.name).await? {
                return Err(Error::Conflict(format!(
                    "{} has nothing in its folders yet.",
                    app.name
                )));
            }
        }
        engine.pull_if_missing(IMAGE).await?;
        let mounted: Vec<_> = folders
            .into_iter()
            .map(|Folder { name, path }| Folder {
                name,
                path: format!("{ROOT}{path}"),
            })
            .collect();
        let visit = Visit {
            programs: self.programs.clone(),
            task: format!("files-{}", session()?),
            _slot: slot,
        };
        // It goes on when the browser goes away in the middle, or the container
        // could appear after it was cleaned up.
        let starting = tokio::spawn(async move {
            let helper = Helper {
                task: &visit.task,
                image: IMAGE,
                memory_mb: MEMORY_MB,
                env: Vec::new(),
                command: Some(vec!["sleep".into(), LIFETIME.into()]),
                folders: &mounted,
                sandbox: false,
            };
            let engine = &visit.programs.engine;
            let id = engine.create_helper(&helper).await?;
            engine.start(&id).await?;
            Ok::<_, Error>((visit, id))
        });
        let started = starting.await;
        let (visit, id) = started.map_err(|err| Error::Internal(err.to_string()))??;
        let command = [
            "sh",
            "-c",
            READ,
            "sh",
            action,
            &escape(&place.dir),
            &escape(&place.name),
            &limit.map(|limit| limit.to_string()).unwrap_or_default(),
        ]
        .map(str::to_owned);
        let (exec, output) = engine.stream(&id, &command, &[]).await?;
        let mut output = Box::pin(output.try_filter_map(async |chunk| {
            Ok(match chunk {
                LogOutput::StdOut { message } => Some(message),
                _ => None,
            })
        }));
        let mut first = Vec::new();
        let end = loop {
            if let Some(end) = first.iter().position(|byte| *byte == b'\n') {
                break end;
            }
            match output.try_next().await? {
                Some(chunk) => first.extend(chunk),
                None => return Err(refusal(engine.exit_code(&exec).await?, action)),
            }
        };
        let rest = Bytes::from(first.split_off(end + 1));
        let size = std::str::from_utf8(&first[..end])
            .ok()
            .and_then(|line| line.strip_prefix("ok ")?.parse().ok())
            .ok_or_else(|| Error::Internal("The files could not be read.".into()))?;
        let state = (visit, exec, output);
        let content = stream::try_unfold(state, async |(visit, exec, mut output)| {
            if let Some(chunk) = output.try_next().await? {
                return Ok(Some((chunk, (visit, exec, output))));
            }
            // Otherwise half of a file would look like all of it.
            match visit.programs.engine.exit_code(&exec).await? {
                0 => Ok(None),
                _ => Err(Error::Internal(
                    "Something changed while it was read.".into(),
                )),
            }
        });
        Ok((size, Box::pin(stream::iter([Ok(rest)]).chain(content))))
    }
}

/// The container that reads, which goes away with this.
struct Visit {
    programs: Programs,
    task: String,
    _slot: OwnedSemaphorePermit,
}

impl Drop for Visit {
    fn drop(&mut self) {
        let (engine, task) = (self.programs.engine.clone(), self.task.clone());
        tokio::spawn(async move {
            if let Err(err) = engine.clean_up(Some(&task)).await {
                eprintln!("error: could not remove a container that read files: {err}");
            }
        });
    }
}

impl Place {
    fn new(path: &[u8], folders: &[Folder]) -> Result<Self> {
        let missing = || Error::NotFound("There is no such file here.".into());
        let mut parts = path.split(|byte| *byte == b'/');
        let valid = path.len() <= MAX_PATH
            && parts.next() == Some(b"")
            && !path.contains(&0)
            && parts.all(|part| !matches!(part, b"" | b"." | b".."));
        let is_inside = folders.iter().any(|folder| {
            path.strip_prefix(folder.path.as_bytes())
                .is_some_and(|rest| rest.is_empty() || rest[0] == b'/')
        });
        if !valid || !is_inside {
            return Err(missing());
        }
        let name = name_of(path);
        let above = &path[..path.len() - name.len() - 1];
        Ok(Self {
            dir: [ROOT.as_bytes(), above].concat(),
            name: name.to_vec(),
        })
    }
}

fn name_of(path: &[u8]) -> &[u8] {
    path.rsplit(|byte| *byte == b'/').next().unwrap_or_default()
}

fn slow() -> Error {
    Error::Conflict("The files took too long to read. Try again.".into())
}

fn refusal(code: i64, action: &str) -> Error {
    match code {
        4 => Error::Invalid("This is a link, which can lead outside of the folder.".into()),
        5 if action == "file" => Error::Invalid("This is not a file.".into()),
        5 => Error::Invalid("This is not a folder.".into()),
        _ => Error::NotFound("It is not there anymore.".into()),
    }
}

/// Docker only takes text, and a name can be anything. `printf` turns it back.
fn escape(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("\\0{byte:03o}")).collect()
}

/// A path as it goes in an address.
pub fn encode(path: &[u8]) -> String {
    let mut text = String::new();
    for &byte in path {
        if byte.is_ascii_alphanumeric() || b"/-_.~".contains(&byte) {
            text.push(byte.into());
        } else {
            text += &format!("%{byte:02X}");
        }
    }
    text
}

/// The value of `path` in the query of an address, byte by byte.
pub fn decode(query: &str) -> Option<Vec<u8>> {
    value_of("path", query)
}

pub fn value_of(field: &str, query: &str) -> Option<Vec<u8>> {
    let mut pairs = query.split('&').filter_map(|pair| pair.split_once('='));
    let (_, value) = pairs.find(|(name, _)| *name == field)?;
    let mut bytes = value.bytes();
    let mut path = Vec::new();
    while let Some(byte) = bytes.next() {
        path.push(match byte {
            b'%' => {
                let mut digit = || char::from(bytes.next()?).to_digit(16);
                (digit()? * 16 + digit()?) as u8
            }
            b'+' => b' ',
            byte => byte,
        });
    }
    Some(path)
}

/// No name can have a `/`, so two of them only appear where an entry begins.
fn parse_list(dir: &[u8], list: &[u8]) -> Listing {
    let mut entries = Vec::new();
    let mut rest = list.strip_prefix(b"//").unwrap_or_default();
    while !rest.is_empty() && entries.len() <= MAX_ENTRIES {
        let next = rest.windows(3).position(|bytes| bytes == b"\n//");
        let (entry, after) = match next {
            Some(end) => (&rest[..end], &rest[end + 3..]),
            None => (rest.strip_suffix(b"\n").unwrap_or(rest), &[][..]),
        };
        entries.extend(parse_entry(dir, entry));
        rest = after;
    }
    let truncated = entries.len() > MAX_ENTRIES || list.len() > MAX_LIST;
    entries.truncate(MAX_ENTRIES);
    entries.sort_by_cached_key(|entry| (entry.kind != Kind::Folder, entry.name.to_lowercase()));
    Listing { entries, truncated }
}

fn parse_entry(dir: &[u8], entry: &[u8]) -> Option<Entry> {
    let mut fields = entry.splitn(4, |byte| *byte == b' ');
    let mut text = || std::str::from_utf8(fields.next()?).ok();
    let (mode, size, modified_at) = (text()?, text()?, text()?);
    let name = fields.next()?.strip_prefix(b"./")?;
    let kind = match u32::from_str_radix(mode, 16).ok()? & 0o170_000 {
        0o040_000 => Kind::Folder,
        0o100_000 => Kind::File,
        0o120_000 => Kind::Link,
        _ => Kind::Other,
    };
    Some(Entry {
        name: String::from_utf8_lossy(name).into_owned(),
        path: encode(&[dir, b"/", name].concat()),
        kind,
        size: size.parse().ok()?,
        modified_at: modified_at.parse().ok()?,
    })
}

fn as_text(mut content: Vec<u8>, truncated: bool) -> Option<String> {
    if let Err(err) = std::str::from_utf8(&content)
        && truncated
        && err.error_len().is_none()
    {
        // The cut was in the middle of a letter.
        content.truncate(err.valid_up_to());
    }
    String::from_utf8(content)
        .ok()
        .filter(|text| !text.contains('\0'))
}

/// Says that the browser has to save it, and under which name.
pub fn attachment(name: &[u8], end: &str) -> String {
    let name = String::from_utf8_lossy(name);
    let name = format!("{name}{end}");
    let plain: String = name
        .chars()
        .map(|c| match c {
            '"' | '\\' | '%' | '/' => '_',
            c if c.is_ascii_graphic() || c == ' ' => c,
            _ => '_',
        })
        .collect();
    let whole = encode(name.replace('/', "_").as_bytes());
    format!("attachment; filename=\"{plain}\"; filename*=UTF-8''{whole}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folders() -> Vec<Folder> {
        ["/data", "/srv/up loads"]
            .map(|path| Folder {
                name: String::new(),
                path: path.into(),
            })
            .to_vec()
    }

    #[test]
    fn only_paths_inside_of_the_folders_work() {
        let place = |path: &[u8]| Place::new(path, &folders()).ok();
        let expected = |dir: &str, name: &[u8]| {
            Some(Place {
                dir: dir.into(),
                name: name.into(),
            })
        };
        assert_eq!(place(b"/data"), expected("/files", b"data"));
        assert_eq!(
            place(b"/srv/up loads/a\n/\xff"),
            expected("/files/srv/up loads/a\n", b"\xff")
        );
        for wrong in [
            &b""[..],
            b"/",
            b"data",
            b"/srv",
            b"/database",
            b"/etc/passwd",
            b"/data/",
            b"/data//a",
            b"/data/../etc",
            b"/data/./a",
            b"/data/..",
            b"/data/a\0b",
        ] {
            assert_eq!(place(wrong), None, "{wrong:?}");
        }
        assert_eq!(place(&[b"/data/", &[b'a'; 5000][..]].concat()), None);
    }

    #[test]
    fn a_list_survives_any_name() {
        let list = b"//81a4 12 1798081445 ./<img src=x>\n//41ed 4096 5 ./a\nb 1 2 .\n\
            //a1ff 4 -7 ./link\n//81a4 0 6 ./\xffx\n//11a4 0 6 ./pipe\n";
        let Listing { entries, truncated } = parse_list(b"/data", list);
        let found: Vec<_> = entries
            .iter()
            .map(|e| (e.name.as_str(), e.path.as_str(), e.kind, e.size))
            .collect();
        assert_eq!(
            found,
            [
                ("a\nb 1 2 .", "/data/a%0Ab%201%202%20.", Kind::Folder, 4096),
                ("<img src=x>", "/data/%3Cimg%20src%3Dx%3E", Kind::File, 12),
                ("link", "/data/link", Kind::Link, 4),
                ("pipe", "/data/pipe", Kind::Other, 0),
                ("\u{fffd}x", "/data/%FFx", Kind::File, 0),
            ]
        );
        assert!(!truncated);
        assert!(parse_list(b"/data", b"").entries.is_empty());

        let many = b"//81a4 0 6 ./x\n".repeat(MAX_ENTRIES + 1);
        let listing = parse_list(b"/data", &many);
        assert_eq!(listing.entries.len(), MAX_ENTRIES);
        assert!(listing.truncated);
    }

    #[test]
    fn a_path_comes_back_as_it_was() {
        let path = b"/data/a b&path=%2F+\n\xff\"";
        assert_eq!(decode(&format!("x=1&path={}", encode(path))).unwrap(), path);
        for wrong in ["", "path", "path=%2", "path=%zz", "other=/data"] {
            assert_eq!(decode(wrong), None, "{wrong}");
        }
        assert_eq!(escape(b"a\n\xff"), "\\0141\\0012\\0377");
    }

    #[test]
    fn a_name_stays_inside_of_its_header() {
        let header = attachment(b"a\"\r\nSet-Cookie: x\xff/\xc3\xa9.html", "");
        assert_eq!(
            header,
            "attachment; filename=\"a___Set-Cookie: x___.html\"; \
             filename*=UTF-8''a%22%0D%0ASet-Cookie%3A%20x%EF%BF%BD_%C3%A9.html"
        );
        assert!(header.bytes().all(|byte| (32..127).contains(&byte)));
    }

    #[test]
    fn only_text_is_shown_as_text() {
        assert_eq!(as_text(b"ol\xc3\xa1".into(), false), Some("olá".into()));
        assert_eq!(as_text(b"ol\xc3".into(), true), Some("ol".into()));
        assert_eq!(as_text(b"ol\xc3".into(), false), None);
        assert_eq!(as_text(b"\x89PNG\0".into(), true), None);
        assert_eq!(as_text(b"a\0".into(), false), None);
    }
}
