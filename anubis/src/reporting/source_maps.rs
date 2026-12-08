//! Turning a browser's stack back into source files and lines.
//!
//! A production bundle is minified: its stack frames name `index-1a2b3c.js`,
//! line 1, column 48213, and a function called `Xe`. That reads as nothing in
//! an issue, and it fingerprints badly too, because the bundle's name, the
//! columns, and the minified names all change with every build, so one fault
//! would be a new issue after every deploy.
//!
//! The build writes source maps beside the bundle and then moves them out of
//! what is served, so nobody can download the application's source from the
//! deployment; `@jalapenolabs/anubis/vite`'s `anubisBuild()` does both, and
//! writes the build's name beside them as `build.txt`. [`SourceMaps`] is the
//! server's half: it indexes that directory once at boot and maps each frame
//! of a browser's stack back to the source file, line, and column before the
//! report is fingerprinted. The build it reads is the deployed one, which
//! [`super::browser`] compares a chunk that failed to load against.
//!
//! A mapped frame names no function. The name a map holds at a position is the
//! identifier written there (`Error`, for a `throw new Error(..)`), not the
//! function the frame is in, and printing it where a browser prints the
//! function would mislead whoever reads the stack.
//!
//! # What it trusts
//!
//! A stack is a stranger's text. A frame is looked up by the **file name** of
//! the script it names, and only in the index built at boot, so nothing a
//! browser sends ever becomes a path on this machine. A frame naming a script
//! the build did not produce (an extension's, an old deploy's, another site's)
//! is left as the browser wrote it.
//!
//! # What a stranger can make it do
//!
//! Parsing a map is the one costly thing here, and the stack is the caller's.
//! So every bound is on what one report may ask for, past which its frames
//! are filed as sent:
//!
//! - **[`MAX_SCRIPTS_PER_REPORT`] scripts and [`MAX_FRAMES_PER_REPORT`] frames**,
//!   its stack and its component stack together.
//! - **One parse at a time**, for the whole process: a map is parsed on the
//!   blocking pool, which password hashing shares, so concurrent reports must
//!   never park it. A report waits at most [`PARSE_WAIT`] for its turn.
//! - **[`MAX_PARSED_MAPS`] parsed maps** kept, least recently used first out,
//!   so a report cycling through more scripts than the cache holds evicts its
//!   own rather than everyone's.
//!
//! # What it never sends
//!
//! Only a source's path, a line, and a column leave a map. Its
//! `sourcesContent`, the application's source itself, stays on the server.

use std::collections::{HashMap, VecDeque};
use std::fmt::{self, Debug, Formatter};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;

use regex::Regex;
use sourcemap::DecodedMap;
use tokio::sync::Semaphore;
use tokio::task::JoinError;

/// The file `anubisBuild()` writes beside the maps, naming the build.
const BUILD_FILE: &str = "build.txt";

/// How many parsed maps a process keeps in memory.
///
/// A parsed map is several times its file, and a large application splits
/// into dozens of chunks, but a fault is almost always in the few that every
/// page loads. Past the bound the cache starts over, which costs a parse, not
/// a wrong answer.
pub const MAX_PARSED_MAPS: usize = 32;

/// How deep the index walks into the maps directory.
///
/// A Vite build writes everything one level down, under `assets/`; the bound
/// only matters for a directory nobody meant to point at.
const MAX_DEPTH: usize = 8;

/// Most scripts one report may have looked up.
///
/// A real fault's stack crosses the entry chunk, a vendor chunk, and the lazy
/// route it happened in. Without a bound, one report naming a different script
/// per line could make the server parse a map per line.
pub const MAX_SCRIPTS_PER_REPORT: usize = 3;

/// Most frames one report may have mapped. The fingerprint reads three, and an
/// issue is read for a few more.
pub const MAX_FRAMES_PER_REPORT: usize = 30;

/// Longest a report waits for its turn to parse a map, after which its frames
/// in that script are filed as sent.
pub const PARSE_WAIT: Duration = Duration::from_secs(2);

/// Most lines of a stack that are read for frames.
///
/// A recursion overflow can carry thousands; the frames worth reading are the
/// first few, and the rest would only cost lookups.
const MAX_LINES: usize = 200;

/// One frame's location, in the forms every browser writes it.
///
/// Chrome writes `at fn (https://host/assets/index-1a2b.js:1:4821)`, Firefox
/// and Safari `fn@https://host/assets/index-1a2b.js:1:4821`. What they share is
/// the script's URL followed by `:line:column`, and that is all this matches:
/// an optional scheme and host, a path ending in the script's file name, an
/// optional query (Vite's development server adds `?t=`), then two numbers.
static FRAME_LOCATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?P<url>(?:(?P<scheme>[a-zA-Z][a-zA-Z0-9+.\-]*)://[^\s/()@]*)?/(?:[^\s/()@?#:]*/)*(?P<file>[^\s/()@?#:]+))(?:[?#][^\s()@]*?)?:(?P<line>\d+):(?P<column>\d+)",
    )
    .expect("the frame location pattern is valid")
});

/// A browser's stack, with every frame the maps know rewritten to source.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ResolvedStack {
    /// The whole stack: mapped frames rewritten, everything else as it came.
    pub text: String,
    /// Each frame in order, written the same way whichever browser sent it,
    /// with nothing in it that changes from build to build but what normalizing
    /// masks anyway. What a fingerprint is taken from.
    pub frames: Vec<String>,
}

/// The frontend build's source maps, indexed by the script each one describes.
///
/// Cheap to clone; every clone shares one index and one cache. [`SourceMaps::none`]
/// maps nothing, which is what a deployment without `SOURCE_MAPS_DIR` and
/// every development server run with.
#[derive(Clone)]
pub struct SourceMaps {
    inner: Option<Arc<Inner>>,
}

struct Inner {
    /// The script's file name (`index-1a2b.js`) to the map that describes it.
    index: HashMap<String, PathBuf>,
    /// Parsed maps by script name, least recently used first out.
    parsed: Mutex<Parsed>,
    /// The one permit to parse a map; see the module docs. Shared, so a parse
    /// on the blocking pool holds it until the parse ends.
    parsing: Arc<Semaphore>,
    /// The build the maps describe, from [`BUILD_FILE`].
    build: Option<String>,
}

/// Parsed maps, at most [`MAX_PARSED_MAPS`], the least recently used evicted first.
///
/// A list of at most 32 names is cheaper to reorder than any structure built
/// to avoid it.
#[derive(Default)]
struct Parsed {
    maps: HashMap<String, Loaded>,
    /// Script names, least recently used first.
    order: VecDeque<String>,
}

/// What reading a script's map came to.
#[derive(Clone)]
enum Loaded {
    Map(Arc<DecodedMap>),
    /// The file would not read or parse. Kept, so a broken file is read once
    /// rather than on every report that names it.
    Unreadable,
}

impl Loaded {
    fn into_map(self) -> Option<Arc<DecodedMap>> {
        match self {
            Self::Map(map) => Some(map),
            Self::Unreadable => None,
        }
    }
}

impl Parsed {
    /// The cached answer for `script`, marking it the most recently used.
    fn get(&mut self, script: &str) -> Option<Loaded> {
        let cached = self.maps.get(script)?.clone();
        self.touch(script);
        Some(cached)
    }

    /// Keeps `map` for `script`, evicting the least recently used when full.
    fn insert(&mut self, script: &str, map: Loaded) {
        if self.maps.insert(script.to_owned(), map).is_some() {
            self.touch(script);
            return;
        }
        self.order.push_back(script.to_owned());
        while self.order.len() > MAX_PARSED_MAPS {
            if let Some(evicted) = self.order.pop_front() {
                self.maps.remove(&evicted);
            }
        }
    }

    fn touch(&mut self, script: &str) {
        if let Some(position) = self.order.iter().position(|name| name == script)
            && let Some(name) = self.order.remove(position)
        {
            self.order.push_back(name);
        }
    }
}

impl SourceMaps {
    /// Maps nothing: every frame is filed as the browser sent it.
    #[must_use]
    pub fn none() -> Self {
        Self { inner: None }
    }

    /// Indexes every map under `directory`, once, and reads the build they
    /// describe from its `build.txt`, when the build wrote one.
    ///
    /// A map is a file named `<script>.map`, such as `index-1a2b.js.map`, and
    /// describes the script of the same name. Nothing is parsed until a stack
    /// names its script. Two maps for one script name (which a hashed build
    /// never produces) leave that script unmapped, logged, rather than mapped
    /// by whichever was found first.
    ///
    /// # Errors
    /// Returns the filesystem's error when `directory` cannot be read, which
    /// is a deployment mistake worth stopping the boot for: `SOURCE_MAPS_DIR`
    /// named a directory the build never wrote.
    pub fn open(directory: impl AsRef<Path>) -> io::Result<Self> {
        let directory = directory.as_ref();
        let mut found: HashMap<String, Vec<PathBuf>> = HashMap::new();
        collect(directory, 0, &mut found)?;

        let mut index = HashMap::with_capacity(found.len());
        for (script, mut maps) in found {
            if maps.len() > 1 {
                tracing::warn!(
                    source_maps.script = %script,
                    source_maps.count = maps.len(),
                    "{{source_maps.count}} source maps describe {{source_maps.script}}, so its \
                     frames are filed unmapped",
                );
                continue;
            }
            if let Some(map) = maps.pop() {
                index.insert(script, map);
            }
        }

        let build = match std::fs::read_to_string(directory.join(BUILD_FILE)) {
            Ok(build) => Some(build.trim().to_owned()).filter(|build| !build.is_empty()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };

        tracing::info!(
            source_maps.directory = %directory.display(),
            source_maps.count = index.len(),
            source_maps.build = build.as_deref().unwrap_or("unnamed"),
            "indexed {{source_maps.count}} source maps of build {{source_maps.build}} under \
             {{source_maps.directory}}",
        );
        Ok(Self {
            inner: Some(Arc::new(Inner {
                index,
                parsed: Mutex::new(Parsed::default()),
                parsing: Arc::new(Semaphore::new(1)),
                build,
            })),
        })
    }

    /// Maps nothing, for a deployment whose build is `build`.
    #[cfg(test)]
    pub(crate) fn of_build(build: &str) -> Self {
        Self {
            inner: Some(Arc::new(Inner {
                index: HashMap::new(),
                parsed: Mutex::new(Parsed::default()),
                parsing: Arc::new(Semaphore::new(1)),
                build: Some(build.to_owned()),
            })),
        }
    }

    /// The build the maps describe, which is the deployed frontend's, when the
    /// build named itself.
    #[must_use]
    pub fn build(&self) -> Option<&str> {
        self.inner.as_ref()?.build.as_deref()
    }

    /// How many scripts the index can map.
    #[must_use]
    pub fn len(&self) -> usize {
        self.inner.as_ref().map_or(0, |inner| inner.index.len())
    }

    /// Whether the index can map nothing at all.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// One report's share of the mapping work; see the module docs.
    pub(crate) fn mapping(&self) -> Mapping<'_> {
        Mapping {
            maps: self,
            scripts: HashMap::new(),
            frames_left: MAX_FRAMES_PER_REPORT,
        }
    }

    /// Whether the index holds a map for `script`.
    fn indexes(&self, script: &str) -> bool {
        self.inner
            .as_ref()
            .is_some_and(|inner| inner.index.contains_key(script))
    }

    /// The parsed map for `script`, parsing it the first time it is asked for,
    /// or `None` when it will not parse or its turn did not come in time.
    async fn load(&self, script: &str) -> Option<Arc<DecodedMap>> {
        let inner = self.inner.as_ref()?;
        let path = inner.index.get(script)?;
        if let Some(cached) = inner.cached(script) {
            return cached.into_map();
        }

        let turn = Arc::clone(&inner.parsing).acquire_owned();
        let Ok(Ok(permit)) = tokio::time::timeout(PARSE_WAIT, turn).await else {
            tracing::debug!(
                source_maps.script = %script,
                "no turn to parse the map for {{source_maps.script}} came in time, so its frames \
                 are filed unmapped",
            );
            return None;
        };
        // Another report may have parsed it while this one waited.
        if let Some(cached) = inner.cached(script) {
            return cached.into_map();
        }

        // The parse owns the turn and caches what it finds, so a report
        // abandoned mid-parse (its client gone, its request timed out) neither
        // frees the turn while the parse still runs nor throws the work away.
        let owner = Arc::clone(inner);
        let reading = path.clone();
        let name = script.to_owned();
        let parsing = tokio::task::spawn_blocking(move || {
            let _turn = permit;
            let loaded = parse(&reading);
            owner.remember(&name, loaded.clone());
            loaded
        });

        let loaded = settle(parsing.await, path);
        if matches!(loaded, Loaded::Unreadable) {
            // A parser that panicked remembered nothing.
            inner.remember(script, Loaded::Unreadable);
        }
        loaded.into_map()
    }
}

impl Inner {
    /// What the cache holds for `script`, marking it the most recently used.
    fn cached(&self, script: &str) -> Option<Loaded> {
        self.parsed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(script)
    }

    /// Caches what reading `script`'s map came to.
    fn remember(&self, script: &str, loaded: Loaded) {
        self.parsed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(script, loaded);
    }
}

/// One report's share of the mapping work: the scripts it has looked up, and
/// the frames it may still have mapped.
pub(crate) struct Mapping<'a> {
    maps: &'a SourceMaps,
    scripts: HashMap<String, Option<Arc<DecodedMap>>>,
    frames_left: usize,
}

impl Mapping<'_> {
    /// Maps `stack`, spending from this report's share.
    pub(crate) async fn resolve(&mut self, stack: &str) -> ResolvedStack {
        let mut text = String::with_capacity(stack.len());
        let mut frames = Vec::new();

        for line in stack.lines().take(MAX_LINES) {
            if !text.is_empty() {
                text.push('\n');
            }

            let Some(location) = FRAME_LOCATION.captures(line) else {
                text.push_str(line);
                continue;
            };

            if let Some(mapped) = self.map_frame(&location).await {
                // Indented as both Chrome and Firefox indent their frames, so a
                // mapped stack reads like one the browser wrote.
                text.push_str("    ");
                text.push_str(&mapped);
                frames.push(mapped);
            } else {
                text.push_str(line);
                // The function name is left out: in a minified bundle it is a
                // new letter every build.
                frames.push(format!(
                    "at {}:{}:{}",
                    &location["url"], &location["line"], &location["column"]
                ));
            }
        }

        ResolvedStack { text, frames }
    }

    /// The source location behind one frame, when a map knows it and the
    /// report's share allows it.
    async fn map_frame(&mut self, location: &regex::Captures<'_>) -> Option<String> {
        // Only the application's own scripts are looked up. An extension's
        // script could share a file name with one of the bundle's.
        if location
            .name("scheme")
            .is_some_and(|scheme| !matches!(scheme.as_str(), "http" | "https"))
        {
            return None;
        }
        if self.frames_left == 0 {
            return None;
        }

        let script = &location["file"];
        if !self.maps.indexes(script) {
            return None;
        }
        if !self.scripts.contains_key(script) {
            if self.scripts.len() >= MAX_SCRIPTS_PER_REPORT {
                return None;
            }
            let loaded = self.maps.load(script).await;
            self.scripts.insert(script.to_owned(), loaded);
        }
        let map = self.scripts.get(script)?.as_ref()?;
        self.frames_left -= 1;

        // Browsers count lines and columns from one; maps count from zero.
        let line = location["line"].parse::<u32>().ok()?.checked_sub(1)?;
        let column = location["column"].parse::<u32>().ok()?.checked_sub(1)?;

        let token = map.lookup_token(line, column)?;
        // The nearest mapping may sit on an earlier line of the bundle, which
        // would name source the frame has nothing to do with.
        if token.get_dst_line() != line {
            return None;
        }

        Some(format!(
            "at {}:{}:{}",
            readable_source(token.get_source()?),
            token.get_src_line().saturating_add(1),
            token.get_src_col().saturating_add(1),
        ))
    }
}

/// Reads and parses the map at `path`.
fn parse(path: &Path) -> Loaded {
    std::fs::read(path)
        .map_err(|error| error.to_string())
        .and_then(|bytes| sourcemap::decode_slice(&bytes).map_err(|error| error.to_string()))
        .map_or_else(
            |error| {
                tracing::warn!(
                    source_maps.path = %path.display(),
                    error.message = %error,
                    "the source map {{source_maps.path}} could not be read, so its frames are \
                     filed unmapped: {{error.message}}",
                );
                Loaded::Unreadable
            },
            |map| Loaded::Map(Arc::new(map)),
        )
}

/// What a parse came to, or, when the parser panicked, an unreadable map.
///
/// A panic inside a map's parser must not take the report with it: the
/// script's frames are filed as sent, and the map is not tried again.
fn settle(parsed: Result<Loaded, JoinError>, path: &Path) -> Loaded {
    parsed.unwrap_or_else(|error| {
        tracing::warn!(
            source_maps.path = %path.display(),
            error.message = %error,
            "parsing the source map {{source_maps.path}} failed, so its frames are filed \
             unmapped: {{error.message}}",
        );
        Loaded::Unreadable
    })
}

impl Default for SourceMaps {
    fn default() -> Self {
        Self::none()
    }
}

impl Debug for SourceMaps {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("SourceMaps")
            .field("scripts", &self.len())
            .finish_non_exhaustive()
    }
}

/// Records every `<script>.map` under `directory`, by script name.
fn collect(
    directory: &Path,
    depth: usize,
    found: &mut HashMap<String, Vec<PathBuf>>,
) -> io::Result<()> {
    for entry in std::fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        let kind = entry.file_type()?;

        if kind.is_dir() {
            if depth < MAX_DEPTH {
                collect(&path, depth + 1, found)?;
            }
            continue;
        }

        let Some(script) = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_suffix(".map"))
        else {
            continue;
        };
        if kind.is_file() && !script.is_empty() {
            found.entry(script.to_owned()).or_default().push(path);
        }
    }
    Ok(())
}

/// A map's source path, without the climb out of the build directory.
///
/// Vite writes sources relative to the map, such as `../../src/App.tsx`, and
/// what a person reads in an issue is `src/App.tsx`.
fn readable_source(source: &str) -> &str {
    let mut rest = source;
    loop {
        if let Some(stripped) = rest.strip_prefix("../") {
            rest = stripped;
        } else if let Some(stripped) = rest.strip_prefix("./") {
            rest = stripped;
        } else {
            return rest;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{
        Loaded, MAX_FRAMES_PER_REPORT, MAX_PARSED_MAPS, MAX_SCRIPTS_PER_REPORT, PARSE_WAIT, Parsed,
        SourceMaps, readable_source, settle,
    };

    /// A map for a one-line bundle, `function a(){throw new Error("boom")}`,
    /// built from `src/boom.ts`, where `throw` (column 14 of the bundle) is
    /// written at line 3, column 3, and `new` (column 20) at line 3, column 9.
    const MAP: &str = r#"{"version":3,"file":"index-1a2b3c4d.js","sources":["../../src/boom.ts"],"sourcesContent":["secret source"],"names":[],"mappings":"AAAA,aAEE,MAAM"}"#;

    fn maps() -> (tempdir::Scratch, SourceMaps) {
        let scratch = tempdir::Scratch::new();
        let assets = scratch.path().join("assets");
        std::fs::create_dir_all(&assets).expect("the scratch directory is writable");
        std::fs::write(assets.join("index-1a2b3c4d.js.map"), MAP).expect("the map is written");
        let maps = SourceMaps::open(scratch.path()).expect("the directory is readable");
        (scratch, maps)
    }

    /// Maps of the one-line bundle for each of `scripts`.
    fn maps_for(scripts: &[String]) -> (tempdir::Scratch, SourceMaps) {
        let scratch = tempdir::Scratch::new();
        for script in scripts {
            std::fs::write(scratch.path().join(format!("{script}.map")), MAP)
                .expect("a map is written");
        }
        let maps = SourceMaps::open(scratch.path()).expect("the directory is readable");
        (scratch, maps)
    }

    fn mapped(frames: &[String]) -> usize {
        frames
            .iter()
            .filter(|frame| frame.starts_with("at src/"))
            .count()
    }

    #[tokio::test]
    async fn a_chrome_frame_maps_back_to_its_source() {
        let (_scratch, maps) = maps();
        assert_eq!(maps.len(), 1);

        // Where Chrome puts a `throw new Error(..)`: the column of `new`.
        let resolved = maps
            .mapping()
            .resolve(
                "Error: boom\n    at a (https://app.example.com/assets/index-1a2b3c4d.js:1:20)",
            )
            .await;

        assert_eq!(resolved.frames, vec!["at src/boom.ts:3:9"]);
        assert_eq!(resolved.text, "Error: boom\n    at src/boom.ts:3:9");
        assert!(
            !resolved.text.contains("secret source"),
            "a map's sourcesContent must never leave the server"
        );
    }

    #[tokio::test]
    async fn a_firefox_frame_maps_the_same_as_a_chrome_one() {
        let (_scratch, maps) = maps();

        let chrome = maps
            .mapping()
            .resolve("    at a (https://app.example.com/assets/index-1a2b3c4d.js:1:14)")
            .await;
        let firefox = maps
            .mapping()
            .resolve("a@https://app.example.com/assets/index-1a2b3c4d.js:1:14")
            .await;

        assert_eq!(chrome.frames, vec!["at src/boom.ts:3:3"]);
        assert_eq!(chrome.frames, firefox.frames);
    }

    #[tokio::test]
    async fn a_frame_the_build_did_not_produce_is_left_as_sent() {
        let (_scratch, maps) = maps();

        let resolved = maps
            .mapping()
            .resolve(
                "Error: boom\n    at x (chrome-extension://abcdef/assets/index-1a2b3c4d.js:1:20)\n    \
                 at y (https://app.example.com/assets/index-0000.js?v=3:7:9)\n    at <anonymous>",
            )
            .await;

        assert_eq!(
            resolved.frames,
            vec![
                "at chrome-extension://abcdef/assets/index-1a2b3c4d.js:1:20",
                "at https://app.example.com/assets/index-0000.js:7:9",
            ],
            "an extension's script is never looked up, and the function names are left out",
        );
        assert!(resolved.text.contains("    at <anonymous>"));
    }

    #[tokio::test]
    async fn a_path_in_a_frame_never_reaches_the_filesystem() {
        let (_scratch, maps) = maps();

        let resolved = maps
            .mapping()
            .resolve(
                "at a (https://app.example.com/../../../etc/passwd.js:1:1)\n\
                 at b (https://app.example.com/assets/..%2f..%2findex-1a2b3c4d.js:1:20)",
            )
            .await;

        assert!(
            resolved.frames.iter().all(|frame| !frame.contains("src/")),
            "only a file name in the boot-time index is ever looked up: {:?}",
            resolved.frames,
        );
    }

    #[tokio::test]
    async fn one_report_looks_up_only_a_few_scripts_across_both_its_stacks() {
        let scripts: Vec<String> = (0..MAX_SCRIPTS_PER_REPORT + 2)
            .map(|index| format!("chunk-{index}.js"))
            .collect();
        let (_scratch, maps) = maps_for(&scripts);
        let frame = |script: &String| format!("    at a (https://app.example.com/{script}:1:20)");

        let mut mapping = maps.mapping();
        let stack = mapping.resolve(&frame(&scripts[0])).await;
        let rest: Vec<String> = scripts[1..].iter().map(frame).collect();
        let components = mapping.resolve(&rest.join("\n")).await;

        assert_eq!(mapped(&stack.frames), 1);
        assert_eq!(
            mapped(&components.frames),
            MAX_SCRIPTS_PER_REPORT - 1,
            "the component stack spends from the same share: {:?}",
            components.frames,
        );
    }

    #[tokio::test]
    async fn one_report_maps_only_so_many_frames() {
        let (_scratch, maps) = maps();
        let stack = vec!["    at a (https://app.example.com/assets/index-1a2b3c4d.js:1:20)"; 40];

        let resolved = maps.mapping().resolve(&stack.join("\n")).await;

        assert_eq!(mapped(&resolved.frames), MAX_FRAMES_PER_REPORT);
        assert_eq!(resolved.frames.len(), 40, "the rest are filed as sent");
    }

    #[tokio::test(start_paused = true)]
    async fn a_report_waits_only_so_long_for_its_turn_to_parse() {
        let (_scratch, maps) = maps();
        let inner = maps.inner.as_ref().expect("the maps are indexed");
        // Another report is parsing, and goes on parsing.
        let _parsing = inner.parsing.acquire().await.expect("the permit is there");

        let started = tokio::time::Instant::now();
        let resolved = maps
            .mapping()
            .resolve("    at a (https://app.example.com/assets/index-1a2b3c4d.js:1:20)")
            .await;

        assert_eq!(mapped(&resolved.frames), 0, "filed as sent");
        assert!(started.elapsed() >= PARSE_WAIT);
        assert!(started.elapsed() < PARSE_WAIT + Duration::from_secs(1));
        assert!(
            inner.cached("index-1a2b3c4d.js").is_none(),
            "a turn that did not come is no verdict on the map"
        );
    }

    #[tokio::test]
    async fn a_report_abandoned_mid_parse_leaves_the_parse_its_turn_and_its_result() {
        use futures_util::FutureExt as _;

        let (_scratch, maps) = maps();
        let inner = maps.inner.as_ref().expect("the maps are indexed");

        // Polled once, as far as the parse, then dropped: its client hung up.
        let abandoned = maps
            .mapping()
            .resolve("    at a (https://app.example.com/assets/index-1a2b3c4d.js:1:20)")
            .boxed()
            .now_or_never();
        drop(abandoned);

        // The turn comes back only once the parse is over, which cached its map.
        let _turn = inner
            .parsing
            .acquire()
            .await
            .expect("the permit comes back");
        assert!(
            matches!(inner.cached("index-1a2b3c4d.js"), Some(Loaded::Map(_))),
            "the parse finished and was kept for the next report"
        );
    }

    #[test]
    fn the_cache_lets_go_of_the_least_recently_used_map() {
        let mut parsed = Parsed::default();
        for index in 0..MAX_PARSED_MAPS {
            parsed.insert(&format!("chunk-{index}.js"), Loaded::Unreadable);
        }
        // The oldest is used again, so it is no longer the oldest.
        assert!(parsed.get("chunk-0.js").is_some());

        parsed.insert("chunk-new.js", Loaded::Unreadable);

        assert!(parsed.get("chunk-0.js").is_some(), "a map in use stays");
        assert!(
            parsed.get("chunk-1.js").is_none(),
            "the least recently used goes"
        );
        assert_eq!(parsed.maps.len(), MAX_PARSED_MAPS);
    }

    #[tokio::test]
    async fn a_parser_that_panicked_leaves_its_frames_as_sent() {
        let died = tokio::task::spawn_blocking(|| -> Loaded { panic!("a parser fell over") }).await;

        let settled = settle(died, std::path::Path::new("assets/index-1a2b3c4d.js.map"));

        assert!(matches!(settled, Loaded::Unreadable));
    }

    #[tokio::test]
    async fn nothing_maps_without_a_directory() {
        let resolved = SourceMaps::none()
            .mapping()
            .resolve("at a (https://app.example.com/assets/index-1a2b3c4d.js:1:20)")
            .await;

        assert_eq!(
            resolved.frames,
            vec!["at https://app.example.com/assets/index-1a2b3c4d.js:1:20"]
        );
        assert_eq!(SourceMaps::none().build(), None);
    }

    #[test]
    fn the_deployed_build_is_read_from_beside_the_maps() {
        let (scratch, unnamed) = maps();
        assert_eq!(unnamed.build(), None);

        std::fs::write(scratch.path().join("build.txt"), "1.4.0\n").expect("written");
        let named = SourceMaps::open(scratch.path()).expect("the directory is readable");

        assert_eq!(named.build(), Some("1.4.0"));
    }

    #[test]
    fn a_source_path_drops_its_climb_out_of_the_build() {
        assert_eq!(readable_source("../../src/App.tsx"), "src/App.tsx");
        assert_eq!(readable_source("./src/App.tsx"), "src/App.tsx");
        assert_eq!(readable_source("src/App.tsx"), "src/App.tsx");
    }

    /// A directory removed when the test ends, so no test leaves files behind.
    mod tempdir {
        use std::path::{Path, PathBuf};

        pub struct Scratch(PathBuf);

        impl Scratch {
            pub fn new() -> Self {
                let path = std::env::temp_dir()
                    .join(format!("anubis-source-maps-{}", uuid::Uuid::new_v4()));
                std::fs::create_dir_all(&path).expect("the temporary directory is writable");
                Self(path)
            }

            pub fn path(&self) -> &Path {
                &self.0
            }
        }

        impl Drop for Scratch {
            fn drop(&mut self) {
                let _ignored = std::fs::remove_dir_all(&self.0);
            }
        }
    }
}
