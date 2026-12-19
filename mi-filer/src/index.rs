//! The index: every file and folder a scan found, in memory as columns (one vector per
//! field), ordered by name. A search runs through the names in that order, so its results
//! need no sorting by name; `path_rank` does the same for sorting by folder. Saved to disk
//! between runs, so the last scan shows at once while the next one runs.

use std::borrow::Cow;
use std::ffi::OsStr;
use std::fs;
use std::io::{self, BufWriter, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// No parent: a scan's root.
pub const NONE: u32 = u32::MAX;

pub const FILE: u8 = 0;
pub const DIR: u8 = 1;
pub const LINK: u8 = 2;
pub const OTHER: u8 = 3;

/// What a column sorts by.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Column {
    Name,
    Path,
    Size,
    Modified,
    User,
}

/// Entries as a scan adds them (any order), before `finish` sorts them by name.
#[derive(Default)]
pub struct Raw {
    names: Vec<u8>,
    /// Where each name starts in `names`.
    name_at: Vec<u32>,
    parent: Vec<u32>,
    size: Vec<u64>,
    mtime: Vec<i64>,
    uid: Vec<u32>,
    kind: Vec<u8>,
}

impl Raw {
    /// Adds an entry; returns its id (until `finish`).
    pub fn push(
        &mut self,
        name: &[u8],
        parent: u32,
        kind: u8,
        size: u64,
        mtime: i64,
        uid: u32,
    ) -> u32 {
        let id = self.parent.len() as u32;
        self.name_at.push(self.names.len() as u32);
        self.names.extend_from_slice(name);
        self.parent.push(parent);
        self.kind.push(kind);
        self.size.push(size);
        self.mtime.push(mtime);
        self.uid.push(uid);
        id
    }

    pub fn len(&self) -> usize {
        self.parent.len()
    }

    fn name(&self, i: usize) -> &[u8] {
        let end = self
            .name_at
            .get(i + 1)
            .map_or(self.names.len(), |&e| e as usize);
        &self.names[self.name_at[i] as usize..end]
    }

    /// Sorted by name (ignoring ASCII case), parents renumbered, the path order worked out.
    pub fn finish(self, scanned: i64) -> Index {
        let n = self.len();
        let mut order: Vec<u32> = (0..n as u32).collect();
        order.sort_unstable_by(|&a, &b| {
            let (x, y) = (self.name(a as usize), self.name(b as usize));
            fold_cmp(x, y).then(x.cmp(y)).then(a.cmp(&b))
        });
        let mut new_id = vec![0u32; n];
        for (new, &old) in order.iter().enumerate() {
            new_id[old as usize] = new as u32;
        }
        let mut ix = Index {
            names: Vec::with_capacity(self.names.len()),
            name_at: Vec::with_capacity(n + 1),
            parent: Vec::with_capacity(n),
            size: Vec::with_capacity(n),
            mtime: Vec::with_capacity(n),
            uid: Vec::with_capacity(n),
            kind: Vec::with_capacity(n),
            path_rank: Vec::new(),
            scanned,
        };
        for &old in &order {
            let o = old as usize;
            ix.name_at.push(ix.names.len() as u32);
            ix.names.extend_from_slice(self.name(o));
            let p = self.parent[o];
            ix.parent
                .push(if p == NONE { NONE } else { new_id[p as usize] });
            ix.size.push(self.size[o]);
            ix.mtime.push(self.mtime[o]);
            ix.uid.push(self.uid[o]);
            ix.kind.push(self.kind[o]);
        }
        ix.name_at.push(ix.names.len() as u32);
        ix.path_rank = path_ranks(&ix.parent, &ix.kind);
        ix
    }
}

pub struct Index {
    names: Vec<u8>,
    /// Where each name starts in `names`, plus one past the last.
    name_at: Vec<u32>,
    parent: Vec<u32>,
    size: Vec<u64>,
    /// Seconds since 1970.
    mtime: Vec<i64>,
    uid: Vec<u32>,
    kind: Vec<u8>,
    /// The position when sorted by folder path, then name.
    path_rank: Vec<u32>,
    /// When the scan finished, in seconds since 1970.
    pub scanned: i64,
}

impl Index {
    pub fn len(&self) -> usize {
        self.parent.len()
    }

    pub fn name(&self, i: u32) -> &[u8] {
        let i = i as usize;
        &self.names[self.name_at[i] as usize..self.name_at[i + 1] as usize]
    }

    pub fn name_str(&self, i: u32) -> Cow<'_, str> {
        String::from_utf8_lossy(self.name(i))
    }

    pub fn kind(&self, i: u32) -> u8 {
        self.kind[i as usize]
    }

    /// Files only: folders and links have none shown.
    pub fn size(&self, i: u32) -> Option<u64> {
        (self.kind(i) == FILE).then(|| self.size[i as usize])
    }

    pub fn mtime(&self, i: u32) -> i64 {
        self.mtime[i as usize]
    }

    pub fn uid(&self, i: u32) -> u32 {
        self.uid[i as usize]
    }

    /// The entry's full path.
    pub fn path(&self, i: u32) -> PathBuf {
        let mut bytes = Vec::new();
        self.path_bytes(i, &mut bytes);
        PathBuf::from(OsStr::from_bytes(&bytes))
    }

    /// The folder it's in.
    pub fn folder(&self, i: u32) -> PathBuf {
        match self.parent[i as usize] {
            NONE => PathBuf::new(),
            p => self.path(p),
        }
    }

    /// The full path into `out` (cleared first): the root's name is its path.
    fn path_bytes(&self, i: u32, out: &mut Vec<u8>) {
        out.clear();
        let mut chain = vec![i];
        while let Some(&p) = chain.last().map(|&c| &self.parent[c as usize])
            && p != NONE
        {
            chain.push(p);
        }
        for &c in chain.iter().rev() {
            if !out.is_empty() && out.last() != Some(&b'/') {
                out.push(b'/');
            }
            out.extend_from_slice(self.name(c));
        }
    }

    /// The entries matching `query`, in name order: each word must be in the name, ignoring
    /// case; a word with a `/` must be in the full path instead. A word with `*` or `?` must
    /// match the whole name (or path) as a wildcard. Empty: everything. Never the roots
    /// themselves.
    pub fn search(&self, query: &str) -> Vec<u32> {
        let words: Vec<Needle> = query.split_whitespace().map(Needle::new).collect();
        let (in_path, in_name): (Vec<&Needle>, Vec<&Needle>) =
            words.iter().partition(|w| w.bytes.contains(&b'/'));
        let n = self.len();
        let threads = std::thread::available_parallelism()
            .map_or(4, |t| t.get())
            .min(16);
        let chunk = n.div_ceil(threads).max(1);
        std::thread::scope(|s| {
            let parts: Vec<_> = (0..n)
                .step_by(chunk)
                .map(|start| {
                    let (in_path, in_name) = (&in_path, &in_name);
                    s.spawn(move || {
                        let mut path = Vec::new();
                        (start..(start + chunk).min(n))
                            .map(|i| i as u32)
                            .filter(|&i| {
                                if self.parent[i as usize] == NONE {
                                    return false;
                                }
                                let name = self.name(i);
                                if !in_name.iter().all(|w| w.found_in(name)) {
                                    return false;
                                }
                                if in_path.is_empty() {
                                    return true;
                                }
                                self.path_bytes(i, &mut path);
                                in_path.iter().all(|w| w.found_in(&path))
                            })
                            .collect::<Vec<u32>>()
                    })
                })
                .collect();
            parts.into_iter().flat_map(|p| p.join().unwrap()).collect()
        })
    }

    /// Sorts search results (in name order) by `column`; ties stay in name order.
    pub fn sort(&self, ids: &mut [u32], column: Column, descending: bool) {
        fn by<K: Ord>(ids: &mut [u32], descending: bool, key: impl Fn(u32) -> K) {
            match descending {
                false => ids.sort_by_key(|&i| key(i)),
                true => ids.sort_by_key(|&i| std::cmp::Reverse(key(i))),
            }
        }
        match column {
            Column::Name if descending => ids.reverse(),
            Column::Name => {}
            Column::Path => by(ids, descending, |i| self.path_rank[i as usize]),
            Column::Size => by(ids, descending, |i| self.size(i)),
            Column::Modified => by(ids, descending, |i| self.mtime(i)),
            Column::User => by(ids, descending, |i| self.uid(i)),
        }
    }

    /// Writes the index to `file`, through a temporary file so a crash never leaves half
    /// of one.
    pub fn save(&self, file: &Path) -> io::Result<()> {
        if let Some(dir) = file.parent() {
            fs::create_dir_all(dir)?;
        }
        let tmp = file.with_extension("tmp");
        let mut out = BufWriter::new(fs::File::create(&tmp)?);
        out.write_all(MAGIC)?;
        out.write_all(&self.scanned.to_le_bytes())?;
        out.write_all(&(self.len() as u64).to_le_bytes())?;
        out.write_all(&(self.names.len() as u64).to_le_bytes())?;
        out.write_all(&self.names)?;
        for v in [&self.name_at, &self.parent, &self.uid, &self.path_rank] {
            v.iter().try_for_each(|x| out.write_all(&x.to_le_bytes()))?;
        }
        self.size
            .iter()
            .try_for_each(|x| out.write_all(&x.to_le_bytes()))?;
        self.mtime
            .iter()
            .try_for_each(|x| out.write_all(&x.to_le_bytes()))?;
        out.write_all(&self.kind)?;
        out.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        fs::rename(tmp, file)
    }

    /// Reads what `save` wrote; anything else (an older format, a cut-off file) is an error.
    pub fn load(file: &Path) -> io::Result<Index> {
        let bytes = fs::read(file)?;
        let bad = || io::Error::new(io::ErrorKind::InvalidData, "not a mi-filer index");
        let mut rest = &bytes[..];
        let mut take = |len: usize| -> io::Result<&[u8]> {
            let (head, tail) = rest.split_at_checked(len).ok_or_else(bad)?;
            rest = tail;
            Ok(head)
        };
        if take(8)? != MAGIC {
            return Err(bad());
        }
        let num = |b: &[u8]| u64::from_le_bytes(b.try_into().unwrap());
        let scanned = num(take(8)?) as i64;
        let n = usize::try_from(num(take(8)?)).map_err(|_| bad())?;
        let names_len = usize::try_from(num(take(8)?)).map_err(|_| bad())?;
        if n >= NONE as usize || names_len > u32::MAX as usize {
            return Err(bad());
        }
        let names = take(names_len)?.to_vec();
        let u32s = |b: &[u8]| -> Vec<u32> {
            b.as_chunks()
                .0
                .iter()
                .map(|c| u32::from_le_bytes(*c))
                .collect()
        };
        let name_at = u32s(take((n + 1) * 4)?);
        let parent = u32s(take(n * 4)?);
        let uid = u32s(take(n * 4)?);
        let path_rank = u32s(take(n * 4)?);
        let size = take(n * 8)?
            .as_chunks()
            .0
            .iter()
            .map(|c| u64::from_le_bytes(*c))
            .collect();
        let mtime = take(n * 8)?
            .as_chunks()
            .0
            .iter()
            .map(|c| i64::from_le_bytes(*c))
            .collect();
        let kind = take(n)?.to_vec();
        let fits = rest.is_empty()
            && name_at.first() == Some(&0)
            && name_at.last() == Some(&(names_len as u32))
            && name_at.windows(2).all(|w| w[0] <= w[1])
            && parent.iter().all(|&p| p == NONE || (p as usize) < n)
            && path_rank.iter().all(|&r| (r as usize) < n)
            && kind.iter().all(|&k| k <= OTHER);
        if !fits {
            return Err(bad());
        }
        Ok(Index {
            names,
            name_at,
            parent,
            size,
            mtime,
            uid,
            kind,
            path_rank,
            scanned,
        })
    }
}

const MAGIC: &[u8; 8] = b"MIFILER1";

/// Names compared ignoring ASCII case.
fn fold_cmp(a: &[u8], b: &[u8]) -> std::cmp::Ordering {
    let fold = |s: &[u8]| s.iter().map(u8::to_ascii_lowercase).collect::<Vec<_>>();
    match (a.is_ascii(), b.is_ascii()) {
        // Without allocating, for the usual names.
        (true, true) => a
            .iter()
            .map(u8::to_ascii_lowercase)
            .cmp(b.iter().map(u8::to_ascii_lowercase)),
        _ => fold(a).cmp(&fold(b)),
    }
}

/// The position of each entry when sorted by its folder's path, then by name. Folders get
/// their path order depth first, each one's subfolders by name (ids are in name order);
/// entries then go by their folder's place, counted out.
fn path_ranks(parent: &[u32], kind: &[u8]) -> Vec<u32> {
    let n = parent.len();
    let mut start = vec![0u32; n + 1];
    for &p in parent.iter().filter(|&&p| p != NONE) {
        start[p as usize + 1] += 1;
    }
    for i in 0..n {
        start[i + 1] += start[i];
    }
    let mut fill = start.clone();
    let mut children = vec![0u32; start[n] as usize];
    for (i, &p) in parent.iter().enumerate().filter(|(_, p)| **p != NONE) {
        children[fill[p as usize] as usize] = i as u32;
        fill[p as usize] += 1;
    }
    let roots: Vec<u32> = (0..n as u32)
        .filter(|&i| parent[i as usize] == NONE)
        .collect();
    let mut folder_order = vec![0u32; n];
    let mut folders = 0u32;
    let mut stack: Vec<u32> = roots.iter().rev().copied().collect();
    while let Some(d) = stack.pop() {
        folder_order[d as usize] = folders;
        folders += 1;
        let kids = &children[start[d as usize] as usize..start[d as usize + 1] as usize];
        stack.extend(kids.iter().rev().filter(|&&c| kind[c as usize] == DIR));
    }
    // Roots first, then everyone else by (their folder's order, id).
    let mut next = vec![0u32; folders as usize + 1];
    for &p in parent.iter().filter(|&&p| p != NONE) {
        next[folder_order[p as usize] as usize + 1] += 1;
    }
    next[0] = roots.len() as u32;
    for i in 0..folders as usize {
        next[i + 1] += next[i];
    }
    let mut rank = vec![0u32; n];
    let mut root_rank = 0;
    for (i, &p) in parent.iter().enumerate() {
        if p == NONE {
            rank[i] = root_rank;
            root_rank += 1;
        } else {
            let slot = &mut next[folder_order[p as usize] as usize];
            rank[i] = *slot;
            *slot += 1;
        }
    }
    rank
}

/// A search word, lowercase.
struct Needle {
    bytes: Vec<u8>,
    ascii: bool,
    /// The word's letters when it has `*` or `?`: a wildcard for the whole name.
    wild: Option<Vec<char>>,
}

impl Needle {
    fn new(word: &str) -> Self {
        let lower = word.to_lowercase();
        Self {
            ascii: lower.is_ascii(),
            wild: lower.contains(['*', '?']).then(|| lower.chars().collect()),
            bytes: lower.into_bytes(),
        }
    }

    /// Whether it's in `hay` (or matches all of it, for a wildcard), ignoring case: ASCII
    /// without allocating; others against `hay` lowercased.
    fn found_in(&self, hay: &[u8]) -> bool {
        let n = &self.bytes;
        if let Some(chars) = &self.wild {
            if self.ascii && hay.is_ascii() {
                return wildcard(n, hay, |p, h| p == h.to_ascii_lowercase());
            }
            let hay: Vec<char> = String::from_utf8_lossy(hay)
                .to_lowercase()
                .chars()
                .collect();
            return wildcard(chars, &hay, |p, h| p == h);
        }
        if self.ascii {
            return hay
                .windows(n.len())
                .any(|w| w.iter().zip(n).all(|(a, b)| a.to_ascii_lowercase() == *b));
        }
        let lower = String::from_utf8_lossy(hay).to_lowercase();
        lower.as_bytes().windows(n.len()).any(|w| w == &n[..])
    }
}

/// Whether `pattern` matches all of `hay`: `*` any run, `?` any one letter. Backtracks only
/// to the last `*`, so it stays linear-ish on long names.
fn wildcard<T: Copy + PartialEq + From<u8>>(
    pattern: &[T],
    hay: &[T],
    eq: impl Fn(T, T) -> bool,
) -> bool {
    let (star, one) = (T::from(b'*'), T::from(b'?'));
    let (mut p, mut h, mut back) = (0, 0, None);
    while h < hay.len() {
        if p < pattern.len() && pattern[p] == star {
            back = Some((p, h));
            p += 1;
        } else if p < pattern.len() && (pattern[p] == one || eq(pattern[p], hay[h])) {
            p += 1;
            h += 1;
        } else if let Some((bp, bh)) = back {
            back = Some((bp, bh + 1));
            p = bp + 1;
            h = bh + 1;
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&c| c == star)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// /r with folders b and A, files in them: r/b/x.TXT, r/A/y.txt, r/A/Zed, r/c.txt.
    fn sample() -> Index {
        let mut raw = Raw::default();
        let r = raw.push(b"/r", NONE, DIR, 0, 0, 0);
        let b = raw.push(b"b", r, DIR, 0, 50, 0);
        let a = raw.push(b"A", r, DIR, 0, 40, 0);
        raw.push(b"x.TXT", b, FILE, 300, 10, 1000);
        raw.push(b"y.txt", a, FILE, 100, 30, 0);
        raw.push(b"Zed", a, FILE, 200, 20, 1000);
        raw.push(b"c.txt", r, FILE, 50, 5, 0);
        raw.push("Äpfel".as_bytes(), r, FILE, 1, 1, 0);
        raw.finish(123)
    }

    fn names(ix: &Index, ids: &[u32]) -> Vec<String> {
        ids.iter().map(|&i| ix.name_str(i).into_owned()).collect()
    }

    #[test]
    fn search_in_name_order_ignoring_case_and_paths_with_a_slash() {
        let ix = sample();
        assert_eq!(
            names(&ix, &ix.search("")),
            ["A", "b", "c.txt", "x.TXT", "y.txt", "Zed", "Äpfel"]
        );
        assert_eq!(names(&ix, &ix.search("TXT")), ["c.txt", "x.TXT", "y.txt"]);
        assert_eq!(names(&ix, &ix.search("t x.")), ["x.TXT"], "every word");
        assert_eq!(names(&ix, &ix.search("äPF")), ["Äpfel"], "not only ASCII");
        assert_eq!(
            names(&ix, &ix.search("a/")),
            ["y.txt", "Zed"],
            "in the path"
        );
        assert_eq!(names(&ix, &ix.search("/r/b/x")), ["x.TXT"]);
        assert_eq!(
            names(&ix, &ix.search("*.txt")),
            ["c.txt", "x.TXT", "y.txt"],
            "wildcard, ignoring case"
        );
        assert!(
            ix.search("*.tx").is_empty(),
            "a wildcard matches the whole name"
        );
        assert_eq!(
            names(&ix, &ix.search("?.txt y")),
            ["y.txt"],
            "with other words"
        );
        assert_eq!(names(&ix, &ix.search("ä*l")), ["Äpfel"], "not only ASCII");
        assert_eq!(
            names(&ix, &ix.search("?pfel")),
            ["Äpfel"],
            "? is one letter"
        );
        assert_eq!(
            names(&ix, &ix.search("*/a/*")),
            ["y.txt", "Zed"],
            "on paths"
        );
        assert_eq!(names(&ix, &ix.search("z*d*")), ["Zed"]);
        assert!(ix.search("nothing").is_empty());
        let x = ix.search("x.txt")[0];
        assert_eq!(
            (ix.path(x), ix.folder(x)),
            (PathBuf::from("/r/b/x.TXT"), PathBuf::from("/r/b"))
        );
    }

    #[test]
    fn sorting_by_each_column_keeps_ties_in_name_order() {
        let ix = sample();
        let sorted = |column, descending| {
            let mut ids = ix.search("");
            ix.sort(&mut ids, column, descending);
            names(&ix, &ids)
        };
        assert_eq!(sorted(Column::Name, true)[0], "Äpfel");
        // Folder by folder (/r, then /r/A, then /r/b), by name within each.
        assert_eq!(
            sorted(Column::Path, false),
            ["A", "b", "c.txt", "Äpfel", "y.txt", "Zed", "x.TXT"]
        );
        // Folders have no size: first, in name order.
        assert_eq!(
            sorted(Column::Size, false),
            ["A", "b", "Äpfel", "c.txt", "y.txt", "Zed", "x.TXT"]
        );
        assert_eq!(sorted(Column::Modified, true)[..3], ["b", "A", "y.txt"]);
        assert_eq!(sorted(Column::User, true)[..2], ["x.TXT", "Zed"]);
    }

    #[test]
    fn saved_and_loaded_the_same_and_damaged_files_refused() {
        let ix = sample();
        let file = std::env::temp_dir().join(format!("mi-filer-test-{}.index", std::process::id()));
        ix.save(&file).unwrap();
        let back = Index::load(&file).unwrap();
        assert_eq!(back.scanned, 123);
        assert_eq!(
            names(&back, &back.search("txt")),
            names(&ix, &ix.search("txt"))
        );
        let x = back.search("x.txt")[0];
        assert_eq!(
            (back.path(x), back.size(x), back.mtime(x), back.uid(x)),
            (PathBuf::from("/r/b/x.TXT"), Some(300), 10, 1000)
        );

        let bytes = fs::read(&file).unwrap();
        fs::write(&file, &bytes[..bytes.len() - 1]).unwrap();
        assert!(Index::load(&file).is_err(), "cut off");
        let mut bad = bytes.clone();
        bad[0] = b'X';
        fs::write(&file, &bad).unwrap();
        assert!(Index::load(&file).is_err(), "another format");
        fs::remove_file(&file).unwrap();
    }
}
