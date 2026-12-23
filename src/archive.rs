//! Files inside archives: `'zip://<archive>/<member>'` and
//! `'tar://<archive>/<member>'` in SQL. ucnb fetches the members asked
//! for into a private folder and hands DuckDB the local path.
//!
//! Zip and plain tar are read by seeking, so over HTTPS and S3 only the
//! index and the wanted members are downloaded. A `.tar.gz` has no index
//! and is read from the start.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};

/// How ucnb itself may fetch from a source (DuckDB has its own copy).
#[derive(Clone)]
pub enum Cred {
    Bearer(String),
    S3 {
        key: String,
        secret: String,
        token: Option<String>,
        region: Option<String>,
        endpoint: Option<String>,
    },
}

// shortcut: fixed limits against zip bombs, make them config when someone needs more.
const MAX_BYTES: u64 = 50 << 30;
const MAX_FILES: usize = 50_000;
/// Range requests start small (a header) and double while reading on.
const FIRST: u64 = 64 << 10;
const CHUNK: u64 = 4 << 20;

#[derive(Debug, PartialEq, Clone, Copy)]
enum Kind {
    Zip,
    Tar,
    TarGz,
}

#[derive(Debug, PartialEq)]
pub struct Spec {
    kind: Kind,
    pub archive: String,
    /// A file inside, a glob, or empty for a listing.
    member: String,
}

/// Parse `zip://…` or `tar://…`; `None` if `literal` is not one.
pub fn parse(literal: &str) -> Option<Result<Spec>> {
    let rest = literal
        .strip_prefix("zip://")
        .or_else(|| literal.strip_prefix("tar://"))?;
    let lower = rest.to_ascii_lowercase();
    let cut = [
        (".zip", Kind::Zip),
        (".tar.gz", Kind::TarGz),
        (".tgz", Kind::TarGz),
        (".tar", Kind::Tar),
    ]
    .into_iter()
    .filter_map(|(ext, kind)| {
        // The archive name ends at the first such extension followed by `/` or the end.
        let at = lower
            .match_indices(ext)
            .map(|(i, _)| i + ext.len())
            .find(|&end| matches!(lower.as_bytes().get(end), None | Some(b'/')))?;
        Some((at, kind))
    })
    .min_by_key(|(at, _)| *at);
    Some(match cut {
        None => Err(anyhow!(
            "{literal:?}: the archive must end in .zip, .tar, .tar.gz or .tgz"
        )),
        Some((at, kind)) => {
            let member = rest[at..].trim_start_matches('/');
            match member.split('/').any(|part| part == "..")
                || member.contains('\\')
                || rest[..at].contains("/../")
            {
                true => Err(anyhow!(
                    "{literal:?}: `..` is not allowed in an archive path"
                )),
                false => Ok(Spec {
                    kind,
                    archive: rest[..at].to_owned(),
                    member: member.to_owned(),
                }),
            }
        }
    })
}

/// `*` and `?` stay inside one folder; `**` crosses folders.
fn glob(pattern: &[u8], name: &[u8]) -> bool {
    match (pattern, name) {
        ([], []) => true,
        ([b'*', b'*', rest @ ..], _) => (0..=name.len()).any(|i| glob(rest, &name[i..])),
        ([b'*', rest @ ..], _) => (0..=name.len())
            .take_while(|&i| i == 0 || name[i - 1] != b'/')
            .any(|i| glob(rest, &name[i..])),
        ([b'?', rest @ ..], [c, tail @ ..]) => *c != b'/' && glob(rest, tail),
        ([p, rest @ ..], [c, tail @ ..]) => p == c && glob(rest, tail),
        _ => false,
    }
}

/// A member name as a path that cannot leave the folder it is unpacked into.
fn safe(name: &str) -> Option<PathBuf> {
    let path = Path::new(name);
    let ok = !name.contains('\\')
        && path
            .components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
    ok.then(|| {
        path.components()
            .filter(|c| matches!(c, Component::Normal(_)))
            .collect()
    })
}

/// Where one archive's members are unpacked.
struct Unpack<'a> {
    spec: &'a Spec,
    dest: &'a Path,
    bytes: u64,
    files: usize,
    listing: Vec<(String, u64)>,
}

impl Unpack<'_> {
    /// Take one entry: record it for a listing, or write it out if it is wanted.
    fn entry(&mut self, name: &str, size: u64, data: &mut dyn Read) -> Result<()> {
        if self.spec.member.is_empty() {
            self.listing.push((name.to_owned(), size));
            return Ok(());
        }
        if !glob(self.spec.member.as_bytes(), name.as_bytes()) {
            return Ok(());
        }
        let rel = safe(name)
            .with_context(|| format!("{name:?} in the archive is not a safe file name"))?;
        self.files += 1;
        if self.files > MAX_FILES {
            bail!("more than {MAX_FILES} files match; narrow the pattern");
        }
        let path = self.dest.join(rel);
        std::fs::create_dir_all(path.parent().context("no parent folder")?)?;
        // Count what is really written: the size an archive declares cannot be trusted.
        let room = MAX_BYTES - self.bytes;
        let written = io::copy(&mut data.take(room + 1), &mut File::create(&path)?)?;
        if written > room {
            std::fs::remove_file(&path).ok();
            bail!(
                "the archive unpacks to more than {} GB; narrow the pattern",
                MAX_BYTES >> 30
            );
        }
        self.bytes += written;
        Ok(())
    }

    /// The local path to put in the SQL in place of the archive address.
    fn finish(self) -> Result<PathBuf> {
        if self.spec.member.is_empty() {
            let path = self.dest.join("_contents.csv");
            let mut out = File::create(&path)?;
            writeln!(out, "name,size")?;
            for (name, size) in &self.listing {
                writeln!(out, "\"{}\",{size}", name.replace('"', "\"\""))?;
            }
            return Ok(path);
        }
        if self.files == 0 {
            bail!(
                "nothing in {} matches {:?}; SELECT * FROM '{}://{}' lists what is inside",
                self.spec.archive,
                self.spec.member,
                if self.spec.kind == Kind::Zip {
                    "zip"
                } else {
                    "tar"
                },
                self.spec.archive
            );
        }
        Ok(self.dest.join(&self.spec.member))
    }
}

/// Unpack what `spec` asks for from `input` under `root`; returns the
/// local path (or glob) to read instead.
pub fn unpack<R: Read + Seek>(spec: &Spec, input: R, root: &Path) -> Result<PathBuf> {
    // `root` is one fetch's own folder, so nothing from an earlier query is ever read.
    let dest = root.to_path_buf();
    std::fs::create_dir_all(&dest)?;
    let mut un = Unpack {
        spec,
        dest: &dest,
        bytes: 0,
        files: 0,
        listing: Vec::new(),
    };
    let exact = !spec.member.is_empty() && !spec.member.contains(['*', '?']);
    match spec.kind {
        Kind::Zip => {
            let mut zip = zip::ZipArchive::new(input).context("not a readable zip file")?;
            for i in 0..zip.len() {
                // From the index alone: a member is only opened if it is wanted.
                let (name, size, dir) = {
                    let e = zip.by_index_data(i)?;
                    (e.name()?.into_owned(), e.size(), e.is_dir())
                };
                match (dir, glob(spec.member.as_bytes(), name.as_bytes())) {
                    (true, _) => {}
                    (false, true) => un.entry(&name, size, &mut zip.by_index(i)?)?,
                    (false, false) => un.entry(&name, size, &mut io::empty())?,
                }
            }
        }
        Kind::Tar => {
            // A plain tar is walked by seeking past the members not wanted.
            let mut tar = tar::Archive::new(input);
            walk_tar(tar.entries_with_seek()?, &mut un, exact)?;
        }
        Kind::TarGz => {
            let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(input));
            walk_tar(tar.entries()?, &mut un, exact)?;
        }
    }
    un.finish()
}

fn walk_tar<R: Read>(entries: tar::Entries<'_, R>, un: &mut Unpack<'_>, exact: bool) -> Result<()> {
    for entry in entries {
        let mut entry = entry.context("not a readable tar file")?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let (name, size) = (entry.path()?.to_string_lossy().into_owned(), entry.size());
        un.entry(&name, size, &mut entry)?;
        // One named file: stop as soon as it has been found.
        if exact && un.files == 1 {
            break;
        }
    }
    Ok(())
}

/// A remote file read in ranges, so seeking costs nothing and only the
/// parts that are read are downloaded.
pub struct Ranged {
    rt: tokio::runtime::Handle,
    http: reqwest::Client,
    url: reqwest::Url,
    cred: Option<Cred>,
    len: u64,
    pos: u64,
    buf: Vec<u8>,
    at: u64,
    step: u64,
    /// Bytes downloaded so far, for the log.
    pub fetched: u64,
}

fn signed(
    req: reqwest::RequestBuilder,
    url: &reqwest::Url,
    cred: Option<&Cred>,
) -> Result<reqwest::RequestBuilder> {
    use aws_sigv4::http_request::{
        PayloadChecksumKind, PercentEncodingMode, SignableBody, SignableRequest, SigningSettings,
        UriPathNormalizationMode, sign,
    };
    Ok(match cred {
        None => req,
        Some(Cred::Bearer(token)) => req.bearer_auth(token),
        Some(Cred::S3 {
            key,
            secret,
            token,
            region,
            ..
        }) => {
            let identity =
                aws_credential_types::Credentials::new(key, secret, token.clone(), None, "ucnb")
                    .into();
            let mut settings = SigningSettings::default();
            // S3's own rules: the path is signed exactly as sent, with a payload hash header.
            settings.percent_encoding_mode = PercentEncodingMode::Single;
            settings.uri_path_normalization_mode = UriPathNormalizationMode::Disabled;
            settings.payload_checksum_kind = PayloadChecksumKind::XAmzSha256;
            let params = aws_sigv4::sign::v4::SigningParams::builder()
                .identity(&identity)
                .region(
                    region
                        .as_deref()
                        .context("set `region` on the S3 source to read archives from it")?,
                )
                .name("s3")
                .time(std::time::SystemTime::now())
                .settings(settings)
                .build()?
                .into();
            let host = match url.port() {
                Some(port) => format!("{}:{port}", url.host_str().unwrap_or_default()),
                None => url.host_str().unwrap_or_default().to_owned(),
            };
            let signable = SignableRequest::new(
                "GET",
                url.as_str(),
                [("host", host.as_str())].into_iter(),
                SignableBody::UnsignedPayload,
            )?;
            let (instructions, _) = sign(signable, &params)?.into_parts();
            instructions
                .headers()
                .fold(req, |req, (name, value)| req.header(name, value))
        }
    })
}

impl Ranged {
    fn get(&self, start: u64, end: u64) -> Result<(reqwest::StatusCode, Option<u64>, Vec<u8>)> {
        self.rt.block_on(async {
            let req = self.http.get(self.url.clone()).header(reqwest::header::RANGE, format!("bytes={start}-{end}"));
            let res = signed(req, &self.url, self.cred.as_ref())?.send().await.context("cannot reach the archive")?;
            let status = res.status();
            if status.is_redirection() {
                // Not followed: the new address has not been checked against the allowlist or the source's scope.
                bail!("the archive's address redirects elsewhere ({status}); use its final address");
            }
            if !status.is_success() {
                bail!("the archive could not be read ({status})");
            }
            // `Content-Range: bytes 0-0/1234` carries the whole size.
            let total = res
                .headers()
                .get(reqwest::header::CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.rsplit('/').next()?.parse().ok());
            let whole = res.content_length().filter(|_| status == reqwest::StatusCode::OK);
            if status == reqwest::StatusCode::OK && whole.is_none_or(|n| n > CHUNK) {
                bail!("this server does not allow partial downloads; download the archive and read it from a local path");
            }
            // Never trust the server to send only what was asked for.
            let limit = if status == reqwest::StatusCode::OK { CHUNK } else { end - start + 1 };
            let mut res = res;
            let mut body = Vec::new();
            while let Some(part) = res.chunk().await.context("the download was cut off")? {
                if (body.len() + part.len()) as u64 > limit {
                    bail!("the server sent more than was asked for");
                }
                body.extend_from_slice(&part);
            }
            Ok((status, total.or(whole), body))
        })
    }

    /// Must be called from a blocking thread of a tokio runtime.
    pub fn open(url: reqwest::Url, cred: Option<Cred>) -> Result<Self> {
        let rt = tokio::runtime::Handle::try_current()
            .context("archives over the network need the async runtime")?;
        let mut me = Self {
            rt,
            http: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(std::time::Duration::from_secs(15))
                .timeout(std::time::Duration::from_secs(120))
                .build()?,
            url,
            cred,
            len: 0,
            pos: 0,
            buf: Vec::new(),
            at: 0,
            step: FIRST,
            fetched: 0,
        };
        let (status, total, body) = me.get(0, 0)?;
        me.len = total.context("the server did not say how big the archive is")?;
        if status == reqwest::StatusCode::OK {
            // A small file sent whole: keep it.
            me.fetched = body.len() as u64;
            me.buf = body;
        }
        Ok(me)
    }
}

impl Read for Ranged {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.len || out.is_empty() {
            return Ok(0);
        }
        if self.pos < self.at || self.pos >= self.at + self.buf.len() as u64 {
            // Near the end, take the whole tail: a zip's index is read backwards from there.
            let onward = self.pos == self.at + self.buf.len() as u64 && !self.buf.is_empty();
            self.step = if onward {
                (self.step * 2).min(CHUNK)
            } else {
                FIRST
            };
            let start = if self.pos + self.step > self.len {
                self.len.saturating_sub(self.step)
            } else {
                self.pos
            };
            let end = (start + self.step).min(self.len) - 1;
            let (_, _, body) = self.get(start, end).map_err(io::Error::other)?;
            if body.is_empty() {
                return Err(io::Error::other("the server sent an empty range"));
            }
            self.fetched += body.len() as u64;
            (self.buf, self.at) = (body, start);
        }
        let from = (self.pos - self.at) as usize;
        let n = out.len().min(self.buf.len() - from);
        out[..n].copy_from_slice(&self.buf[from..from + n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for Ranged {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let pos = match to {
            SeekFrom::Start(p) => Some(p),
            SeekFrom::End(d) => self.len.checked_add_signed(d),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
        };
        self.pos = pos.ok_or_else(|| io::Error::other("seek before the start of the archive"))?;
        Ok(self.pos)
    }
}

/// The web address of an archive and the credential to fetch it with.
/// `sources` are (scope, credential) pairs; the longest matching scope wins.
fn locate(archive: &str, sources: &[(String, Cred)]) -> Result<(reqwest::Url, Option<Cred>)> {
    let cred = sources
        .iter()
        .filter(|(scope, _)| archive.starts_with(scope.as_str()))
        .max_by_key(|(scope, _)| scope.len())
        .map(|(_, c)| c.clone());
    if let Some(rest) = archive.strip_prefix("s3://") {
        let (bucket, key) = rest
            .split_once('/')
            .context("an S3 archive needs a bucket and a key")?;
        let Some(Cred::S3 {
            region, endpoint, ..
        }) = &cred
        else {
            bail!(
                "no [sources] entry covers {archive}; archives are fetched with a source's credential"
            );
        };
        let base = match endpoint {
            Some(e) if e.starts_with("http://") || e.starts_with("https://") => {
                format!("{e}/{bucket}/")
            }
            Some(e) => format!("https://{e}/{bucket}/"),
            None => format!(
                "https://{bucket}.s3.{}.amazonaws.com/",
                region
                    .as_deref()
                    .context("set `region` on the S3 source to read archives from it")?
            ),
        };
        let mut url = reqwest::Url::parse(&base)?;
        // Segment by segment, so characters in a key are encoded and never read as a path.
        url.path_segments_mut()
            .map_err(|_| anyhow!("bad S3 address"))?
            .pop_if_empty()
            .extend(key.split('/'));
        return Ok((url, cred));
    }
    if archive.starts_with("https://") || archive.starts_with("http://") {
        let bearer = cred.filter(|c| matches!(c, Cred::Bearer(_)));
        return Ok((reqwest::Url::parse(archive)?, bearer));
    }
    bail!("archives can be read from a local path, https:// or s3://, not {archive}")
}

/// Fetch what `spec` asks for and return the local path to read instead.
/// `allowed` is the network allowlist when it is on.
pub fn fetch(
    spec: &Spec,
    root: &Path,
    sources: &[(String, Cred)],
    allowed: Option<&[String]>,
) -> Result<PathBuf> {
    let remote = spec.archive.contains("://");
    let name = match remote {
        true => spec.archive.clone(),
        // A real path, so a symlink or `..` cannot step around the allowlist.
        false => {
            let path = Path::new(&spec.archive)
                .canonicalize()
                .with_context(|| format!("cannot find {}", spec.archive))?;
            path.to_string_lossy().into_owned()
        }
    };
    if let Some(list) = allowed
        && !list.iter().any(|a| name.starts_with(a.as_str()))
    {
        bail!("{} is outside the network allowlist", spec.archive);
    }
    if !remote {
        return unpack(spec, File::open(&name)?, root);
    }
    let (url, cred) = locate(&spec.archive, sources)?;
    let mut input = Ranged::open(url, cred)?;
    let size = input.len;
    let out = unpack(spec, &mut input, root)?;
    tracing::info!(
        "{}: downloaded {} of {} bytes",
        spec.archive,
        input.fetched,
        size
    );
    Ok(out)
}

/// Replace every `'zip://…'` and `'tar://…'` string in `text` using `local`.
pub fn rewrite(text: &str, mut local: impl FnMut(&Spec) -> Result<PathBuf>) -> Result<String> {
    if !text.contains("zip://") && !text.contains("tar://") {
        return Ok(text.to_owned());
    }
    let (bytes, mut out, mut i) = (text.as_bytes(), String::with_capacity(text.len()), 0);
    while i < bytes.len() {
        let rest = &text[i..];
        // Skip what is not a string, so an apostrophe in a comment or a name starts nothing.
        let skip = if rest.starts_with("--") {
            rest.find('\n').unwrap_or(rest.len())
        } else if rest.starts_with("/*") {
            rest.find("*/").map_or(rest.len(), |e| e + 2)
        } else if let Some(name) = rest.strip_prefix('"') {
            name.find('"').map_or(rest.len(), |e| e + 2)
        } else if rest.starts_with('\'') {
            // A string ends at a quote that is not doubled.
            let mut end = 1;
            loop {
                match rest[end..].find('\'') {
                    None => break rest.len(),
                    Some(q) if rest[end + q + 1..].starts_with('\'') => end += q + 2,
                    Some(q) => break end + q + 1,
                }
            }
        } else {
            rest.chars().next().map_or(1, char::len_utf8)
        };
        let piece = &rest[..skip];
        let literal = piece
            .strip_prefix('\'')
            .and_then(|p| p.strip_suffix('\''))
            .filter(|_| piece.len() >= 2)
            .map(|p| p.replace("''", "'"));
        match literal.as_deref().and_then(parse) {
            Some(spec) => {
                let path = local(&spec?)?;
                out.push_str(&crate::sql::quote_lit(&path.to_string_lossy()));
            }
            None => out.push_str(piece),
        }
        i += skip;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn spec(text: &str) -> Spec {
        parse(text).unwrap().unwrap()
    }

    #[test]
    fn addresses_split_at_the_archive_extension() {
        assert_eq!(
            spec("zip://s3://b/in/day.zip/sub/a.csv"),
            Spec {
                kind: Kind::Zip,
                archive: "s3://b/in/day.zip".into(),
                member: "sub/a.csv".into()
            }
        );
        assert_eq!(
            spec("tar:///data/x.tar.gz/*.json"),
            Spec {
                kind: Kind::TarGz,
                archive: "/data/x.tar.gz".into(),
                member: "*.json".into()
            }
        );
        assert_eq!(
            spec("tar://https://h.test/a.TGZ"),
            Spec {
                kind: Kind::TarGz,
                archive: "https://h.test/a.TGZ".into(),
                member: String::new()
            }
        );
        assert_eq!(spec("tar://x.tar/y.tar.gz").kind, Kind::Tar);
        assert!(parse("s3://b/a.csv").is_none());
        for bad in [
            "zip://s3://b/a.csv",
            "zip://a.zip/../../etc/passwd",
            "zip://x/../a.zip/f",
            "zip://a.zip/b\\c",
        ] {
            assert!(parse(bad).unwrap().is_err(), "{bad}");
        }
    }

    #[test]
    fn globs_stay_in_a_folder_unless_doubled() {
        for (pattern, name, want) in [
            ("a.csv", "a.csv", true),
            ("*.csv", "a.csv", true),
            ("*.csv", "sub/a.csv", false),
            ("**.csv", "sub/a.csv", true),
            ("sub/*.csv", "sub/a.csv", true),
            ("sub/?.csv", "sub/ab.csv", false),
            ("**/a.csv", "x/y/a.csv", true),
            ("*", "", true),
        ] {
            assert_eq!(
                glob(pattern.as_bytes(), name.as_bytes()),
                want,
                "{pattern} vs {name}"
            );
        }
    }

    fn zip_of(files: &[(&str, &str)]) -> Cursor<Vec<u8>> {
        let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, body) in files {
            w.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            w.write_all(body.as_bytes()).unwrap();
        }
        Cursor::new(w.finish().unwrap().into_inner())
    }

    fn tar_of(files: &[(&str, &str)], gz: bool) -> Cursor<Vec<u8>> {
        let mut b = tar::Builder::new(Vec::new());
        for (name, body) in files {
            let mut h = tar::Header::new_gnu();
            h.set_size(body.len() as u64);
            h.set_mode(0o644);
            h.set_cksum();
            b.append_data(&mut h, name, body.as_bytes()).unwrap();
        }
        let raw = b.into_inner().unwrap();
        Cursor::new(match gz {
            false => raw,
            true => {
                let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
                e.write_all(&raw).unwrap();
                e.finish().unwrap()
            }
        })
    }

    #[test]
    fn members_are_listed_and_unpacked_from_each_kind() {
        let files = [
            ("a.csv", "x\n1\n"),
            ("sub/b.csv", "x\n2\n"),
            ("notes.txt", "hello"),
        ];
        for (scheme, name, input) in [
            ("zip", "t.zip", zip_of(&files)),
            ("tar", "t.tar", tar_of(&files, false)),
            ("tar", "t.tar.gz", tar_of(&files, true)),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let one = unpack(
                &spec(&format!("{scheme}://{name}/sub/b.csv")),
                input.clone(),
                dir.path(),
            )
            .unwrap();
            assert_eq!(std::fs::read_to_string(&one).unwrap(), "x\n2\n", "{name}");
            assert!(
                !one.parent()
                    .unwrap()
                    .parent()
                    .unwrap()
                    .join("a.csv")
                    .exists(),
                "{name}: only what was asked for"
            );

            let all = unpack(
                &spec(&format!("{scheme}://{name}/**.csv")),
                input.clone(),
                dir.path(),
            )
            .unwrap();
            assert!(
                all.ends_with("**.csv") && all.parent().unwrap().join("a.csv").exists(),
                "{name}"
            );
            assert!(!all.parent().unwrap().join("notes.txt").exists());

            let listing = unpack(
                &spec(&format!("{scheme}://{name}")),
                input.clone(),
                dir.path(),
            )
            .unwrap();
            assert_eq!(
                std::fs::read_to_string(listing).unwrap(),
                "name,size\n\"a.csv\",4\n\"sub/b.csv\",4\n\"notes.txt\",5\n",
                "{name}"
            );

            let missing = unpack(
                &spec(&format!("{scheme}://{name}/nope.csv")),
                input,
                dir.path(),
            )
            .unwrap_err()
            .to_string();
            assert!(
                missing.contains("nothing in") && missing.contains("lists what is inside"),
                "{missing}"
            );
        }
    }

    #[test]
    fn a_member_cannot_be_written_outside_its_folder() {
        // A tar whose member name climbs out; built by hand because the tar crate refuses to write one.
        let mut h = tar::Header::new_gnu();
        h.as_old_mut().name[..13].copy_from_slice(b"../escape.csv");
        h.set_size(1);
        h.set_mode(0o644);
        h.set_cksum();
        let mut raw = h.as_bytes().to_vec();
        raw.extend_from_slice(b"x");
        raw.resize(512 * 4, 0);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        let err = unpack(&spec("tar://t.tar/**"), Cursor::new(raw), &root)
            .unwrap_err()
            .to_string();
        assert!(err.contains("not a safe file name"), "{err}");
        assert!(!dir.path().join("escape.csv").exists() && !root.join("escape.csv").exists());
        assert!(
            safe("/etc/passwd").is_none() && safe("a/../../b").is_none() && safe("a\\b").is_none()
        );
        assert_eq!(safe("./a/b.csv").unwrap(), Path::new("a/b.csv"));
    }

    #[test]
    fn only_strings_are_rewritten() {
        let mut seen = Vec::new();
        let sql = "-- don't touch 'zip://c.zip/x'\nSELECT \"it's\", 'it''s', * FROM 'zip://a.zip/f.csv' /* 'tar://c.tar' */ JOIN read_csv('tar://b.tar/*.csv')";
        let out = rewrite(sql, |s| {
            seen.push(s.archive.clone());
            Ok(PathBuf::from(format!("/tmp/o'{}", seen.len())))
        })
        .unwrap();
        assert_eq!(seen, ["a.zip", "b.tar"]);
        assert_eq!(
            out,
            "-- don't touch 'zip://c.zip/x'\nSELECT \"it's\", 'it''s', * FROM '/tmp/o''1' /* 'tar://c.tar' */ JOIN read_csv('/tmp/o''2')"
        );
        assert_eq!(rewrite("SELECT 1", |_| unreachable!()).unwrap(), "SELECT 1");
        assert!(rewrite("SELECT * FROM 'zip://a.zip/../x'", |_| unreachable!()).is_err());
    }
}
