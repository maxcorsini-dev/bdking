//! Modifica di un disco completo: quali tracce togliere da quali clip, e come
//! devono cambiare playlist (MPLS) e informazioni dei clip (CLPI).
//!
//! I menu di un Blu-ray scelgono audio e sottotitoli per **numero** (la posizione
//! nella playlist). Se una traccia sparisse dall'elenco, tutte quelle dopo
//! cambierebbero numero e il menu sceglierebbe la lingua sbagliata. Per questo:
//! - una traccia audio tolta resta nell'elenco, ma punta a una traccia tenuta;
//! - una traccia di sottotitoli tolta resta dichiarata ma è vuota.
//!
//! Le playlist mantengono così la stessa lunghezza e la stessa numerazione.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::filter::{FilterSpec, Filtered};
use crate::reader::Reader;
use crate::{Codec, Error};

/// Tracce scelte da togliere: clip e PID.
pub type Removed = BTreeMap<String, BTreeSet<u16>>;

/// Traccia di un clip come la descrive il CLPI.
#[derive(Debug, Clone, PartialEq)]
pub struct StreamAttr {
    pub pid: u16,
    pub coding_type: u8,
    /// Solo audio: canali e frequenza di campionamento.
    pub format: u8,
    pub language: [u8; 3],
}

impl StreamAttr {
    pub fn codec(&self) -> Codec {
        Codec::from_coding_type(self.coding_type)
    }
}

/// Modifiche a un clip, già controllate.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ClipEdit {
    pub audio: BTreeSet<u16>,
    pub subtitles: BTreeSet<u16>,
    /// Tracce audio che restano nel clip.
    pub kept_audio: Vec<StreamAttr>,
}

impl ClipEdit {
    pub fn removed_pids(&self) -> impl Iterator<Item = u16> + '_ {
        self.audio.iter().chain(&self.subtitles).copied()
    }

    /// Traccia che prende il posto di una tolta: stessa lingua se c'è, altrimenti
    /// la prima tenuta nell'ordine della playlist.
    fn substitute(&self, language: &[u8], order: &[u16]) -> Option<&StreamAttr> {
        let by_order = || {
            order
                .iter()
                .find_map(|p| self.kept_audio.iter().find(|a| a.pid == *p))
        };
        self.kept_audio
            .iter()
            .find(|a| a.language == language)
            .or_else(by_order)
            .or(self.kept_audio.first())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Group {
    Audio,
    Subtitle,
    Other,
}

#[derive(Debug, Clone)]
struct Entry {
    group: Group,
    /// 1: il flusso è nel clip del PlayItem.
    kind: u8,
    sub_path: u8,
    pid: u16,
    pid_offset: usize,
    attr_offset: usize,
    attr_len: usize,
}

#[derive(Debug, Clone)]
struct Item {
    /// Clip principale seguito dagli altri angoli.
    clips: Vec<String>,
    entries: Vec<Entry>,
}

/// Riferimenti di una playlist ai clip, con le posizioni dei campi nel file.
#[derive(Debug, Clone)]
pub struct PlaylistRefs {
    items: Vec<Item>,
    sub_paths: Vec<Vec<String>>,
    clips: BTreeSet<String>,
}

impl PlaylistRefs {
    pub fn parse(buf: &[u8]) -> Result<Self, Error> {
        let mut r = Reader::new(buf);
        let magic = r.ascii(4)?;
        if magic != "MPLS" {
            return Err(Error::BadMagic {
                expected: "MPLS",
                found: magic,
            });
        }
        r.skip(4)?;
        let start = r.u32()? as usize;
        r.seek(start)?;
        r.skip(4 + 2)?;
        let n_items = r.u16()?;
        let n_sub = r.u16()?;
        let mut items = Vec::new();
        for _ in 0..n_items {
            let len = usize::from(r.u16()?);
            let end = r.pos() + len;
            items.push(parse_item(&mut r)?);
            r.seek(end)?;
        }
        let mut sub_paths = Vec::new();
        for _ in 0..n_sub {
            let len = r.u32()? as usize;
            let end = r.pos() + len;
            r.skip(5)?; // riservato, tipo, ripetizione, riservato
            let n = r.u8()?;
            let mut clips = Vec::new();
            for _ in 0..n {
                let len = usize::from(r.u16()?);
                let end = r.pos() + len;
                clips.push(r.ascii(5)?);
                r.skip(4)?;
                let multi = r.u32()? & 1 != 0;
                r.skip(1 + 4 + 4 + 2 + 4)?;
                if multi {
                    let n = r.u8()?;
                    r.skip(1)?;
                    for _ in 1..n {
                        clips.push(r.ascii(5)?);
                        r.skip(5)?;
                    }
                }
                r.seek(end)?;
            }
            r.seek(end)?;
            sub_paths.push(clips);
        }
        let clips = items.iter().flat_map(|i| i.clips.clone()).collect();
        Ok(Self {
            items,
            sub_paths,
            clips,
        })
    }

    /// Clip usati dalla playlist, angoli compresi.
    pub fn clips(&self) -> &BTreeSet<String> {
        &self.clips
    }
}

fn parse_item(r: &mut Reader<'_>) -> Result<Item, Error> {
    let mut clips = vec![r.ascii(5)?];
    r.skip(4)?;
    let multi = r.u16()? & 0x0010 != 0;
    r.skip(1 + 4 + 4 + 8 + 4)?;
    if multi {
        let n = r.u8()?;
        r.skip(1)?;
        for _ in 1..n {
            clips.push(r.ascii(5)?);
            r.skip(5)?;
        }
    }
    r.skip(4)?; // lunghezza della STN_table + riservati
    let n = r.bytes(8)?;
    r.skip(4)?;
    // Ordine nel file: video, audio, PG e PG del picture-in-picture, IG, audio
    // secondario, video secondario, Dolby Vision.
    let (n_video, n_audio, n_pg) = (n[0], n[1], n[2]);
    let (n_ig, n_sec_audio, n_sec_video, n_pip, n_dv) = (n[3], n[4], n[5], n[6], n[7]);
    let mut entries = Vec::new();
    for (count, group) in [
        (n_video, Group::Other),
        (n_audio, Group::Audio),
        (n_pg, Group::Subtitle),
        (n_pip, Group::Other),
        (n_ig, Group::Other),
    ] {
        for _ in 0..count {
            entries.push(parse_entry(r, group)?);
        }
    }
    for _ in 0..n_sec_audio {
        entries.push(parse_entry(r, Group::Other)?);
        skip_refs(r)?;
    }
    for _ in 0..n_sec_video {
        entries.push(parse_entry(r, Group::Other)?);
        skip_refs(r)?;
        skip_refs(r)?;
    }
    for _ in 0..n_dv {
        entries.push(parse_entry(r, Group::Other)?);
    }
    Ok(Item { clips, entries })
}

/// Elenco di riferimenti ad altre tracce, allineato a 2 byte.
fn skip_refs(r: &mut Reader<'_>) -> Result<(), Error> {
    let n = usize::from(r.u8()?);
    r.skip(1 + n + n % 2)
}

fn parse_entry(r: &mut Reader<'_>, group: Group) -> Result<Entry, Error> {
    let len = usize::from(r.u8()?);
    let end = r.pos() + len;
    let kind = r.u8()?;
    let sub_path = match kind {
        2 => {
            let s = r.u8()?;
            r.skip(1)?;
            s
        }
        3 | 4 => r.u8()?,
        _ => 0,
    };
    let pid_offset = r.pos();
    let pid = r.u16()?;
    r.seek(end)?;
    let attr_len = usize::from(r.u8()?);
    let attr_offset = r.pos();
    r.skip(attr_len)?;
    Ok(Entry {
        group,
        kind,
        sub_path,
        pid,
        pid_offset,
        attr_offset,
        attr_len,
    })
}

/// Playlist con le tracce audio tolte sostituite da quelle tenute.
pub fn rewrite_mpls(buf: &[u8], edits: &BTreeMap<String, ClipEdit>) -> Result<Vec<u8>, Error> {
    let refs = PlaylistRefs::parse(buf)?;
    let mut out = buf.to_vec();
    for item in &refs.items {
        let Some(edit) = edits.get(&item.clips[0]) else {
            continue;
        };
        let audio = || {
            item.entries
                .iter()
                .filter(|e| e.group == Group::Audio && e.kind == 1)
        };
        let order: Vec<u16> = audio().map(|e| e.pid).collect();
        for e in audio().filter(|e| edit.audio.contains(&e.pid)) {
            if e.attr_len < 5 {
                return Err(Error::Unexpected("attributi audio della playlist"));
            }
            let a = e.attr_offset;
            let s = edit
                .substitute(&buf[a + 2..a + 5], &order)
                .ok_or(Error::Unexpected("clip senza audio da tenere"))?;
            out[e.pid_offset..e.pid_offset + 2].copy_from_slice(&s.pid.to_be_bytes());
            out[a] = s.coding_type;
            out[a + 1] = s.format;
            out[a + 2..a + 5].copy_from_slice(&s.language);
        }
    }
    Ok(out)
}

// ---- CLPI ----

const PACKETS_OFFSET: usize = 56;

fn be32(buf: &[u8], at: usize) -> Result<u32, Error> {
    Reader::at(buf, at)?.u32()
}

fn put32(buf: &mut [u8], at: usize, v: u32) {
    buf[at..at + 4].copy_from_slice(&v.to_be_bytes());
}

/// Sezione di un CLPI: 4 byte di lunghezza più il contenuto.
fn section(buf: &[u8], start: u32) -> Result<&[u8], Error> {
    let start = start as usize;
    let len = be32(buf, start)? as usize;
    Reader::at(buf, start)?.bytes(4 + len)
}

struct EpEntry {
    coarse_pts: u32,
    /// Prima voce di un gruppo nel file originale.
    first: bool,
    /// I 15 bit alti: angolo, fine dell'immagine I, PTS.
    fine_high: u32,
    spn: u32,
}

struct EpMap {
    pid: u16,
    stream_type: u64,
    entries: Vec<EpEntry>,
}

fn parse_cpi(cpi: &[u8]) -> Result<Vec<EpMap>, Error> {
    if cpi.len() < 8 {
        return Ok(Vec::new());
    }
    const BASE: usize = 6;
    let mut r = Reader::at(cpi, BASE)?;
    r.skip(1)?;
    let n = r.u8()?;
    let mut maps = Vec::new();
    for _ in 0..n {
        let pid = r.u16()?;
        let bits = (u64::from(r.u16()?) << 32) | u64::from(r.u32()?);
        let start = BASE + r.u32()? as usize;
        let n_coarse = ((bits >> 18) & 0xffff) as usize;
        let n_fine = (bits & 0x3_ffff) as usize;
        let fine_start = start + be32(cpi, start)? as usize;
        let mut coarse = Vec::with_capacity(n_coarse);
        let mut c = Reader::at(cpi, start + 4)?;
        for _ in 0..n_coarse {
            let v = c.u32()?;
            coarse.push(((v >> 14) as usize, v & 0x3fff, c.u32()?));
        }
        let mut entries = Vec::with_capacity(n_fine);
        let mut f = Reader::at(cpi, fine_start)?;
        let mut g = 0;
        for i in 0..n_fine {
            while g + 1 < coarse.len() && coarse[g + 1].0 <= i {
                g += 1;
            }
            let &(first, pts, hi) = coarse
                .get(g)
                .ok_or(Error::Unexpected("indice del CLPI vuoto"))?;
            let v = f.u32()?;
            entries.push(EpEntry {
                coarse_pts: pts,
                first: first == i,
                fine_high: v & 0xfffe_0000,
                spn: (hi & 0xfffe_0000) | (v & 0x1_ffff),
            });
        }
        maps.push(EpMap {
            pid,
            stream_type: (bits >> 34) & 0xf,
            entries,
        });
    }
    Ok(maps)
}

fn build_cpi(original: &[u8], maps: &[EpMap]) -> Result<Vec<u8>, Error> {
    let mut head = vec![original[6], maps.len() as u8];
    let mut body = Vec::new();
    let head_len = 2 + 12 * maps.len();
    // Le tabelle iniziano a un indirizzo multiplo di 4 dall'inizio della EP_map.
    let pad = head_len.next_multiple_of(4) - head_len;
    for m in maps {
        let mut coarse: Vec<(usize, u32, u32)> = Vec::new();
        let mut fine = Vec::new();
        let mut group_pts = None;
        for (i, e) in m.entries.iter().enumerate() {
            let split = coarse.last().is_none_or(|c| c.2 >> 17 != e.spn >> 17);
            if split || group_pts != Some(e.coarse_pts) {
                // A metà gruppo il bit basso del PTS si legge dalla voce fine.
                let pts = if e.first {
                    e.coarse_pts
                } else {
                    (e.coarse_pts & !1) | ((e.fine_high >> 27) & 1)
                };
                coarse.push((i, pts, e.spn));
                group_pts = Some(e.coarse_pts);
            }
            fine.extend((e.fine_high | (e.spn & 0x1_ffff)).to_be_bytes());
        }
        if coarse.len() > 0xffff || m.entries.len() > 0x3_ffff {
            return Err(Error::Unexpected("indice del CLPI troppo grande"));
        }
        let bits = (m.stream_type << 34) | ((coarse.len() as u64) << 18) | (m.entries.len() as u64);
        head.extend(m.pid.to_be_bytes());
        head.extend(&bits.to_be_bytes()[2..]);
        head.extend(((head_len + pad + body.len()) as u32).to_be_bytes());
        body.extend((4 + 8 * coarse.len() as u32).to_be_bytes());
        for (i, pts, spn) in coarse {
            body.extend((((i as u32) << 14) | pts).to_be_bytes());
            body.extend(spn.to_be_bytes());
        }
        body.extend(fine);
    }
    let mut out = vec![0; 4];
    out.extend(&original[4..6]);
    out.extend(head);
    out.resize(out.len() + pad, 0);
    out.extend(body);
    let len = out.len() as u32 - 4;
    put32(&mut out, 0, len);
    Ok(out)
}

/// Posizioni (offset nel file) dei campi SPN della SequenceInfo.
fn sequence_spns(seq: &[u8]) -> Result<Vec<usize>, Error> {
    let mut r = Reader::at(seq, 5)?;
    let mut v = Vec::new();
    for _ in 0..r.u8()? {
        v.push(r.pos());
        r.skip(4)?;
        let n = r.u8()?;
        r.skip(1)?;
        for _ in 0..n {
            r.skip(2)?;
            v.push(r.pos());
            r.skip(12)?;
        }
    }
    Ok(v)
}

/// Flussi della ProgramInfo; `emit` riceve ogni programma e ogni flusso.
fn walk_programs(
    prog: &[u8],
    mut program: impl FnMut(&[u8]),
    mut stream: impl FnMut(StreamAttr, &[u8]),
) -> Result<(), Error> {
    let mut r = Reader::at(prog, 5)?;
    for _ in 0..r.u8()? {
        let at = r.pos();
        r.skip(6)?;
        let n = r.u8()?;
        if r.u8()? != 0 {
            return Err(Error::Unexpected("gruppi di flussi nel CLPI"));
        }
        program(&prog[at..r.pos()]);
        for _ in 0..n {
            let at = r.pos();
            let pid = r.u16()?;
            let len = usize::from(r.u8()?);
            let body = r.bytes(len)?;
            let coding_type = *body
                .first()
                .ok_or(Error::Unexpected("flusso senza attributi nel CLPI"))?;
            let codec = Codec::from_coding_type(coding_type);
            let lang_at = if codec.is_audio() || codec == Codec::TextSubtitle {
                2
            } else {
                1
            };
            let mut language = *b"und";
            if !codec.is_video() {
                if let Some(l) = body.get(lang_at..lang_at + 3) {
                    language.copy_from_slice(l);
                }
            }
            stream(
                StreamAttr {
                    pid,
                    coding_type,
                    format: body.get(1).copied().unwrap_or(0),
                    language,
                },
                &prog[at..r.pos()],
            );
        }
    }
    Ok(())
}

/// Un CLPI letto quanto basta per riscriverlo.
#[derive(Debug, Clone)]
pub struct ClipFile {
    raw: Vec<u8>,
    pub streams: Vec<StreamAttr>,
    /// PID che hanno un indice di accesso: non si possono togliere.
    indexed: BTreeSet<u16>,
}

impl ClipFile {
    pub fn parse(raw: Vec<u8>) -> Result<Self, Error> {
        let mut r = Reader::new(&raw);
        let magic = r.ascii(4)?;
        if magic != "HDMV" {
            return Err(Error::BadMagic {
                expected: "HDMV",
                found: magic,
            });
        }
        let mut streams: Vec<StreamAttr> = Vec::new();
        walk_programs(
            section(&raw, be32(&raw, 12)?)?,
            |_| {},
            |s, _| {
                if !streams.iter().any(|o| o.pid == s.pid) {
                    streams.push(s);
                }
            },
        )?;
        let indexed = Self::cpi(&raw)?
            .map(parse_cpi)
            .transpose()?
            .unwrap_or_default()
            .iter()
            .map(|m| m.pid)
            .collect();
        Ok(Self {
            raw,
            streams,
            indexed,
        })
    }

    fn cpi(raw: &[u8]) -> Result<Option<&[u8]>, Error> {
        match be32(raw, 16)? {
            0 => Ok(None),
            start => section(raw, start).map(Some),
        }
    }

    /// Cosa chiedere al filtro dei pacchetti per applicare `edit`.
    pub fn filter_spec(&self, edit: &ClipEdit) -> Result<FilterSpec, Error> {
        let mut spns = BTreeSet::new();
        let seq = section(&self.raw, be32(&self.raw, 8)?)?;
        for at in sequence_spns(seq)? {
            spns.insert(be32(seq, at)?);
        }
        walk_programs(
            section(&self.raw, be32(&self.raw, 12)?)?,
            |p| {
                spns.insert(u32::from_be_bytes([p[0], p[1], p[2], p[3]]));
            },
            |_, _| {},
        )?;
        if let Some(cpi) = Self::cpi(&self.raw)? {
            for m in parse_cpi(cpi)? {
                spns.extend(m.entries.iter().map(|e| e.spn));
            }
        }
        Ok(FilterSpec {
            drop: edit.removed_pids().collect(),
            undeclare: edit.audio.clone(),
            spns: spns.into_iter().collect(),
        })
    }

    /// CLPI per il clip filtrato, e numero di voci dell'indice che nel file
    /// originale non cadevano sulla traccia giusta (0 in un disco sano).
    pub fn rewrite(
        &self,
        edit: &ClipEdit,
        spec: &FilterSpec,
        done: &Filtered,
    ) -> Result<(Vec<u8>, usize), Error> {
        let raw = &self.raw;
        let starts = [be32(raw, 8)?, be32(raw, 12)?, be32(raw, 16)?];
        let (mark, ext) = (be32(raw, 20)?, be32(raw, 24)?);
        let mut out = raw
            .get(..starts[0] as usize)
            .filter(|h| h.len() >= PACKETS_OFFSET + 4)
            .ok_or(Error::Unexpected("ordine delle sezioni del CLPI"))?
            .to_vec();
        put32(&mut out, PACKETS_OFFSET, done.packets_out);

        let mut seq = section(raw, starts[0])?.to_vec();
        for at in sequence_spns(&seq)? {
            let v = done.map(spec, be32(&seq, at)?)?;
            put32(&mut seq, at, v);
        }

        let old = section(raw, starts[1])?;
        // Le due funzioni di `walk_programs` scrivono nello stesso buffer.
        let prog = std::cell::RefCell::new(old[..6].to_vec());
        let count_at = std::cell::Cell::new(0);
        let mut failed = None;
        walk_programs(
            old,
            |p| {
                let mut b = prog.borrow_mut();
                let at = b.len();
                b.extend(p);
                match done.map(spec, u32::from_be_bytes([p[0], p[1], p[2], p[3]])) {
                    Ok(v) => put32(&mut b, at, v),
                    Err(e) => failed = Some(e),
                }
                b[at + 6] = 0;
                count_at.set(at + 6);
            },
            |s, bytes| {
                if !edit.audio.contains(&s.pid) {
                    let mut b = prog.borrow_mut();
                    b.extend(bytes);
                    b[count_at.get()] += 1;
                }
            },
        )?;
        if let Some(e) = failed {
            return Err(e);
        }
        let mut prog = prog.into_inner();
        prog.resize(prog.len().next_multiple_of(2), 0);
        let len = prog.len() as u32 - 4;
        put32(&mut prog, 0, len);

        let mut misplaced = 0;
        let cpi = match Self::cpi(raw)? {
            Some(cpi) if cpi.len() >= 8 => {
                let mut maps = parse_cpi(cpi)?;
                for m in &mut maps {
                    for e in &mut m.entries {
                        let i = spec
                            .spns
                            .binary_search(&e.spn)
                            .map_err(|_| Error::Unexpected("indice del CLPI"))?;
                        let (spn, pid) = done.mapped[i];
                        misplaced += usize::from(pid != Some(m.pid));
                        e.spn = spn;
                    }
                }
                Some(build_cpi(cpi, &maps)?)
            }
            Some(cpi) => Some(cpi.to_vec()),
            None => None,
        };

        let copy = |start: u32| -> Result<Option<Vec<u8>>, Error> {
            Ok(match start {
                0 => None,
                s => Some(section(raw, s)?.to_vec()),
            })
        };
        for (field, data) in [
            (8, Some(seq)),
            (12, Some(prog)),
            (16, cpi),
            (20, copy(mark)?),
            (24, copy(ext)?),
        ] {
            let Some(data) = data else { continue };
            out.resize(out.len().next_multiple_of(4), 0);
            let at = out.len() as u32;
            put32(&mut out, field, at);
            out.extend(data);
        }
        out.resize(out.len().next_multiple_of(4), 0);
        Ok((out, misplaced))
    }
}

// ---- Disco ----

/// Playlist e clip di un disco, letti una volta sola.
#[derive(Debug, Clone, Default)]
pub struct DiscEditor {
    pub playlists: BTreeMap<String, PlaylistRefs>,
    pub clips: BTreeMap<String, ClipFile>,
    /// File che non si riescono a leggere: vengono copiati come sono.
    pub unreadable: Vec<String>,
    /// Per ogni clip, i PID usati in modi che non si possono modificare.
    protected: BTreeMap<String, BTreeSet<u16>>,
    /// Disco 3D: i file interlacciati (SSIF) condividono i dati con gli M2TS.
    pub is_3d: bool,
}

/// Nome senza estensione, se l'estensione è quella attesa.
pub fn stem_if(name: &str, ext: &str) -> Option<String> {
    let (stem, e) = name.rsplit_once('.')?;
    e.eq_ignore_ascii_case(ext).then(|| stem.to_string())
}

impl DiscEditor {
    pub fn load(bdmv: &Path) -> Result<Self, Error> {
        let mut d = Self::default();
        let mut names = Vec::new();
        for entry in std::fs::read_dir(bdmv.join("PLAYLIST"))? {
            names.push(entry?);
        }
        for entry in names {
            let name = entry.file_name().to_string_lossy().into_owned();
            if stem_if(&name, "mpls").is_none() {
                continue;
            }
            match PlaylistRefs::parse(&std::fs::read(entry.path())?) {
                Ok(p) => {
                    d.playlists.insert(name, p);
                }
                Err(_) => d.unreadable.push(name),
            }
        }
        for entry in std::fs::read_dir(bdmv.join("CLIPINF"))? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(stem) = stem_if(&name, "clpi") else {
                continue;
            };
            match ClipFile::parse(std::fs::read(entry.path())?) {
                Ok(c) => {
                    d.clips.insert(stem, c);
                }
                Err(_) => d.unreadable.push(name),
            }
        }
        d.unreadable.sort();
        d.is_3d = std::fs::read_dir(bdmv.join("STREAM").join("SSIF"))
            .is_ok_and(|mut rd| rd.next().is_some());
        d.find_protected();
        Ok(d)
    }

    fn find_protected(&mut self) {
        for (clip, f) in &self.clips {
            self.protected.insert(clip.clone(), f.indexed.clone());
        }
        for p in self.playlists.values() {
            for item in &p.items {
                for e in &item.entries {
                    if e.kind == 1 && e.group != Group::Other {
                        continue;
                    }
                    let clips = match e.kind {
                        2 => p.sub_paths.get(usize::from(e.sub_path)),
                        _ => Some(&item.clips),
                    };
                    for c in clips.into_iter().flatten() {
                        self.protected.entry(c.clone()).or_default().insert(e.pid);
                    }
                }
            }
        }
    }

    /// Clip che contengono questa traccia e da cui si può togliere, tra quelli
    /// della playlist.
    pub fn editable_clips(&self, playlist: &str, pid: u16) -> Vec<&str> {
        let Some(p) = self.playlists.get(playlist).filter(|_| !self.is_3d) else {
            return Vec::new();
        };
        p.clips()
            .iter()
            .map(String::as_str)
            .filter(|c| self.can_remove(c, pid))
            .collect()
    }

    fn is_protected(&self, clip: &str, pid: u16) -> bool {
        self.protected.get(clip).is_some_and(|s| s.contains(&pid))
    }

    fn can_remove(&self, clip: &str, pid: u16) -> bool {
        !self.is_3d
            && self.clips.get(clip).is_some_and(|f| {
                f.streams.iter().any(|s| {
                    s.pid == pid
                        && (s.codec().is_audio() || s.codec() == Codec::PresentationGraphics)
                })
            })
            && !self.is_protected(clip, pid)
    }

    /// Quante altre playlist usano almeno un clip di questa.
    pub fn shared_with(&self, playlist: &str) -> usize {
        let Some(p) = self.playlists.get(playlist) else {
            return 0;
        };
        let clips = p.clips();
        self.playlists
            .iter()
            .filter(|(n, o)| *n != playlist && !o.clips().is_disjoint(clips))
            .count()
    }

    /// Traduce le scelte in modifiche sicure per ogni clip:
    /// - ogni clip con audio ne conserva almeno una traccia;
    /// - gli angoli di una stessa scena restano uguali tra loro;
    /// - le tracce usate in altri modi (picture-in-picture, percorsi secondari) restano.
    pub fn edits(&self, removed: &Removed) -> BTreeMap<String, ClipEdit> {
        let mut sets: BTreeMap<&str, BTreeSet<u16>> = BTreeMap::new();
        for (clip, pids) in removed {
            let mut ok: BTreeSet<u16> = pids
                .iter()
                .copied()
                .filter(|p| self.can_remove(clip, *p))
                .collect();
            let Some(f) = self.clips.get(clip) else {
                continue;
            };
            let audio: Vec<u16> = f
                .streams
                .iter()
                .filter(|s| s.codec().is_audio())
                .map(|s| s.pid)
                .collect();
            if audio.iter().all(|p| ok.contains(p)) {
                if let Some(first) = audio.first() {
                    ok.remove(first);
                }
            }
            sets.insert(clip, ok);
        }
        loop {
            let mut changed = false;
            for item in self.playlists.values().flat_map(|p| &p.items) {
                if item.clips.len() < 2 {
                    continue;
                }
                let get = |c: &String| sets.get(c.as_str()).cloned().unwrap_or_default();
                let common = item
                    .clips
                    .iter()
                    .map(get)
                    .reduce(|a, b| &a & &b)
                    .unwrap_or_default();
                for c in &item.clips {
                    if let Some(s) = sets.get_mut(c.as_str()).filter(|s| **s != common) {
                        *s = common.clone();
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }
        sets.into_iter()
            .filter(|(_, s)| !s.is_empty())
            .map(|(clip, set)| {
                let mut e = ClipEdit::default();
                for s in &self.clips[clip].streams {
                    match (s.codec().is_audio(), set.contains(&s.pid)) {
                        (true, true) => {
                            e.audio.insert(s.pid);
                        }
                        (true, false) => {
                            // Le tracce protette (audio secondario) non possono
                            // sostituire una lingua.
                            if !self.is_protected(clip, s.pid) {
                                e.kept_audio.push(s.clone());
                            }
                        }
                        (false, true) => {
                            e.subtitles.insert(s.pid);
                        }
                        _ => {}
                    }
                }
                (clip.to_string(), e)
            })
            // Senza una traccia sostitutiva l'audio non si può togliere.
            .map(|(c, mut e)| {
                if e.kept_audio.is_empty() {
                    e.audio.clear();
                }
                (c, e)
            })
            .filter(|(_, e)| e.removed_pids().next().is_some())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attr(pid: u16, coding_type: u8, language: &[u8; 3]) -> StreamAttr {
        StreamAttr {
            pid,
            coding_type,
            format: 0x61,
            language: *language,
        }
    }

    fn clip(streams: Vec<StreamAttr>) -> ClipFile {
        ClipFile {
            raw: Vec::new(),
            streams,
            indexed: BTreeSet::new(),
        }
    }

    fn entry(group: Group, kind: u8, pid: u16) -> Entry {
        Entry {
            group,
            kind,
            sub_path: 0,
            pid,
            pid_offset: 0,
            attr_offset: 0,
            attr_len: 5,
        }
    }

    fn playlist(clips: &[&str], entries: Vec<Entry>) -> PlaylistRefs {
        let clips: Vec<String> = clips.iter().map(|c| c.to_string()).collect();
        PlaylistRefs {
            clips: clips.iter().cloned().collect(),
            items: vec![Item { clips, entries }],
            sub_paths: vec![vec!["SUB".into()]],
        }
    }

    fn removed(v: &[(&str, &[u16])]) -> Removed {
        v.iter()
            .map(|(c, p)| (c.to_string(), p.iter().copied().collect()))
            .collect()
    }

    fn audio_clip() -> ClipFile {
        clip(vec![
            attr(0x1011, 0x24, b"und"),
            attr(0x1100, 0x83, b"eng"),
            attr(0x1101, 0x81, b"ita"),
        ])
    }

    #[test]
    fn angles_stay_equal_and_one_audio_remains() {
        let mut d = DiscEditor::default();
        for c in ["A", "B", "C"] {
            d.clips.insert(c.into(), audio_clip());
        }
        d.playlists
            .insert("1".into(), playlist(&["A", "B"], vec![]));
        let e = d.edits(&removed(&[
            ("A", &[0x1100, 0x1101]),
            ("B", &[0x1101]),
            ("C", &[0x1011, 0x1100, 0x1101]),
        ]));
        assert_eq!(e["A"].audio, [0x1101].into());
        assert_eq!(e["B"].audio, [0x1101].into());
        // Il video non si tocca e resta una traccia audio.
        assert_eq!(e["C"].audio, [0x1101].into());
        // Un angolo non scelto annulla la modifica anche sull'altro.
        assert!(d.edits(&removed(&[("A", &[0x1101])])).is_empty());
    }

    #[test]
    fn tracks_used_by_sub_paths_are_protected() {
        let mut d = DiscEditor::default();
        d.clips.insert("A".into(), audio_clip());
        d.clips.insert("SUB".into(), audio_clip());
        d.playlists.insert(
            "1".into(),
            playlist(
                &["A"],
                vec![
                    entry(Group::Audio, 1, 0x1100),
                    entry(Group::Audio, 2, 0x1101),
                    entry(Group::Other, 1, 0x1101),
                ],
            ),
        );
        d.find_protected();
        assert_eq!(d.editable_clips("1", 0x1100), ["A"]);
        assert!(d.editable_clips("1", 0x1101).is_empty());
        assert!(d.edits(&removed(&[("SUB", &[0x1101])])).is_empty());
        // L'unica altra traccia è protetta: niente può prendere il posto dell'inglese.
        assert!(d.edits(&removed(&[("A", &[0x1100])])).is_empty());
    }
}
