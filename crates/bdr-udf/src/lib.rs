//! Scrive immagini ISO nel formato dei Blu-ray: UDF 2.50 con partizione metadati.
//!
//! I dati si scrivono in sequenza, senza conoscere prima la dimensione dei file:
//! lo spazio dei metadati dipende solo dai nomi, quindi si riserva all'inizio e
//! si riempie alla fine. Così il disco si crea in un solo passaggio.
//!
//! Riferimenti: ECMA-167 terza edizione e OSTA UDF 2.50.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Seek, SeekFrom, Write};
use std::time::SystemTime;

pub const SECTOR: usize = 2048;
/// Blocco ECC dei Blu-ray: 32 settori. Metadati e file iniziano su un suo multiplo.
const CLUSTER: u32 = 32;
const MAIN_VDS: u32 = 32;
const INTEGRITY: u32 = 64;
const ANCHOR: u32 = 256;
const PARTITION: u32 = 288;
/// Lunghezza massima di un pezzo di file: sotto 2^30, multipla sia del settore sia
/// dell'unità da 6144 byte dei flussi.
const MAX_EXTENT: u64 = 1_073_737_728;
/// Pezzi che stanno in una voce di file da un settore: circa 122 GB.
const MAX_EXTENTS: usize = (SECTOR - 216) / 16;

const UDF_REVISION: u16 = 0x0250;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("errore di I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("il file {0} non è tra quelli previsti per l'immagine")]
    UnknownFile(String),
    #[error("il file {0} non è stato scritto")]
    MissingFile(String),
    #[error("il nome {0:?} è troppo lungo")]
    NameTooLong(String),
    #[error("il file {0} è troppo grande")]
    FileTooLarge(String),
    #[error("immagine troppo grande")]
    ImageTooLarge,
}

#[derive(Debug, Default)]
struct Dir {
    dirs: BTreeSet<String>,
    files: BTreeSet<String>,
}

#[derive(Debug, Clone, Copy)]
struct Placed {
    /// Primo blocco nella partizione.
    block: u32,
    size: u64,
}

/// Scrittore di un'immagine. I percorsi usano `/`, senza barra iniziale.
pub struct IsoWriter<W: Write + Seek> {
    out: W,
    label: String,
    time: SystemTime,
    /// Cartelle per percorso; la radice è "".
    dirs: BTreeMap<String, Dir>,
    placed: BTreeMap<String, Placed>,
    metadata_blocks: u32,
    /// Prossimo settore libero dell'immagine.
    next: u32,
    current: Option<(String, u32, u64)>,
}

fn split(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

impl<W: Write + Seek> IsoWriter<W> {
    /// Prepara l'immagine con l'elenco di file e cartelle che conterrà.
    pub fn new(
        mut out: W,
        label: &str,
        dirs: impl IntoIterator<Item = String>,
        files: impl IntoIterator<Item = String>,
    ) -> Result<Self, Error> {
        let mut tree: BTreeMap<String, Dir> = BTreeMap::new();
        tree.insert(String::new(), Dir::default());
        fn add_dir(tree: &mut BTreeMap<String, Dir>, path: &str) {
            if tree.contains_key(path) {
                return;
            }
            let (parent, name) = split(path);
            add_dir(tree, parent);
            tree.entry(parent.to_string())
                .or_default()
                .dirs
                .insert(name.to_string());
            tree.insert(path.to_string(), Dir::default());
        }
        for d in dirs {
            add_dir(&mut tree, &d);
        }
        for f in files {
            let (parent, name) = split(&f);
            add_dir(&mut tree, parent);
            tree.entry(parent.to_string())
                .or_default()
                .files
                .insert(name.to_string());
        }
        // Insieme dei file più terminatore, poi una voce per file e cartella e
        // l'elenco di ogni cartella.
        let mut blocks = 2u32;
        for d in tree.values() {
            let mut bytes = fid_len(0);
            for name in d.dirs.iter().chain(&d.files) {
                let n = cs0(name).len();
                if n > 255 {
                    return Err(Error::NameTooLong(name.clone()));
                }
                bytes += fid_len(n);
            }
            blocks += 1 + bytes.div_ceil(SECTOR) as u32 + d.files.len() as u32;
        }
        let metadata_blocks = blocks.next_multiple_of(CLUSTER);
        let next = PARTITION + CLUSTER + metadata_blocks;
        out.seek(SeekFrom::Start(u64::from(next) * SECTOR as u64))?;
        Ok(Self {
            out,
            label: label.to_string(),
            time: SystemTime::now(),
            dirs: tree,
            placed: BTreeMap::new(),
            metadata_blocks,
            next,
            current: None,
        })
    }

    /// Inizia un file previsto: i dati si passano poi con [`Write`].
    pub fn start_file(&mut self, path: &str) -> Result<(), Error> {
        self.end_file()?;
        let (dir, name) = split(path);
        if !self.dirs.get(dir).is_some_and(|d| d.files.contains(name))
            || self.placed.contains_key(path)
        {
            return Err(Error::UnknownFile(path.to_string()));
        }
        self.current = Some((path.to_string(), self.next, 0));
        Ok(())
    }

    fn end_file(&mut self) -> Result<(), Error> {
        let Some((path, start, size)) = self.current.take() else {
            return Ok(());
        };
        if size > MAX_EXTENT * MAX_EXTENTS as u64 {
            return Err(Error::FileTooLarge(path));
        }
        let cluster = u64::from(CLUSTER) * SECTOR as u64;
        let padded = size.next_multiple_of(cluster);
        std::io::copy(
            &mut std::io::Read::take(std::io::repeat(0), padded - size),
            &mut self.out,
        )?;
        self.next = u64::from(start)
            .checked_add(padded / SECTOR as u64)
            .and_then(|n| u32::try_from(n).ok())
            .ok_or(Error::ImageTooLarge)?;
        self.placed.insert(
            path,
            Placed {
                block: start - PARTITION,
                size,
            },
        );
        Ok(())
    }

    /// Scrive i metadati e chiude l'immagine. Restituisce la dimensione in byte.
    pub fn finish(mut self) -> Result<u64, Error> {
        self.end_file()?;
        let metadata = self.metadata()?;
        let mirror = self.next;
        let partition_end = mirror + CLUSTER + self.metadata_blocks;
        let total = partition_end + CLUSTER;
        let partition_len = partition_end - PARTITION;

        // Copia dei metadati in coda, poi la seconda serie di descrittori.
        for (fe_at, file_type) in [(mirror, 251u8), (PARTITION, 250)] {
            let mut head = vec![0u8; CLUSTER as usize * SECTOR];
            let fe = self.metadata_file_entry(fe_at - PARTITION, file_type);
            head[..fe.len()].copy_from_slice(&fe);
            self.write_at(fe_at, &head)?;
            self.write_at(fe_at + CLUSTER, &metadata)?;
        }
        let mut head = vec![0u8; PARTITION as usize * SECTOR];
        for (i, id) in [b"BEA01", b"NSR03", b"TEA01"].iter().enumerate() {
            let at = (16 + i) * SECTOR;
            head[at + 1..at + 6].copy_from_slice(*id);
            head[at + 6] = 1;
        }
        let mirror_block = mirror - PARTITION;
        let place = |buf: &mut [u8], sector: u32, d: &[u8]| {
            let at = sector as usize * SECTOR;
            buf[at..at + d.len()].copy_from_slice(d);
        };
        for (i, d) in self
            .volume_descriptors(MAIN_VDS, partition_len, mirror_block)
            .iter()
            .enumerate()
        {
            place(&mut head, MAIN_VDS + i as u32, d);
        }
        place(&mut head, INTEGRITY, &self.integrity(partition_len));
        place(&mut head, INTEGRITY + 1, &terminator(INTEGRITY + 1));
        let reserve = partition_end;
        place(&mut head, ANCHOR, &anchor(ANCHOR, reserve));
        self.write_at(0, &head)?;

        let mut tail = vec![0u8; CLUSTER as usize * SECTOR];
        for (i, d) in self
            .volume_descriptors(reserve, partition_len, mirror_block)
            .iter()
            .enumerate()
        {
            place(&mut tail, i as u32, d);
        }
        place(&mut tail, CLUSTER - 1, &anchor(total - 1, reserve));
        self.write_at(partition_end, &tail)?;
        self.out.flush()?;
        Ok(u64::from(total) * SECTOR as u64)
    }

    fn write_at(&mut self, sector: u32, data: &[u8]) -> Result<(), Error> {
        self.out
            .seek(SeekFrom::Start(u64::from(sector) * SECTOR as u64))?;
        self.out.write_all(data)?;
        Ok(())
    }

    /// Contenuto della partizione metadati: cartelle e voci dei file.
    fn metadata(&self) -> Result<Vec<u8>, Error> {
        let mut icb: BTreeMap<String, u32> = BTreeMap::new();
        let mut next = 2u32;
        let mut listing = BTreeMap::new();
        for (path, d) in &self.dirs {
            icb.insert(path.clone(), next);
            let len = fid_len(0)
                + d.dirs
                    .iter()
                    .chain(&d.files)
                    .map(|n| fid_len(cs0(n).len()))
                    .sum::<usize>();
            listing.insert(path.clone(), (next + 1, len));
            next += 1 + len.div_ceil(SECTOR) as u32;
            for f in &d.files {
                icb.insert(join(path, f), next);
                next += 1;
            }
        }
        // Numeri unici: la radice ha 0, i valori da 1 a 15 sono riservati.
        let unique = |path: &str| -> u32 {
            if path.is_empty() {
                0
            } else {
                16 + icb[path]
            }
        };
        let mut out = vec![0u8; self.metadata_blocks as usize * SECTOR];
        let mut put = |block: u32, d: &[u8]| {
            let at = block as usize * SECTOR;
            out[at..at + d.len()].copy_from_slice(d);
        };
        put(0, &self.file_set(icb[""]));
        put(1, &terminator(1));
        for (path, d) in &self.dirs {
            let (data_block, len) = listing[path];
            let mut fids = Vec::with_capacity(len);
            let parent = split(path).0;
            let mut add = |name: Option<&str>, target: &str, characteristics: u8| {
                let tag_block = data_block + (fids.len() / SECTOR) as u32;
                let f = file_identifier(
                    name,
                    icb[target],
                    unique(target),
                    characteristics,
                    tag_block,
                );
                fids.extend(f);
            };
            add(None, parent, 0x0a);
            for n in &d.dirs {
                add(Some(n), &join(path, n), 0x02);
            }
            for n in &d.files {
                add(Some(n), &join(path, n), 0);
            }
            put(data_block, &fids);
            let mut ad = Vec::new();
            ad.extend((len as u32).to_le_bytes());
            ad.extend(data_block.to_le_bytes());
            put(
                icb[path],
                &self.file_entry(&Entry {
                    block: icb[path],
                    file_type: 4,
                    long_ads: false,
                    size: len as u64,
                    links: 1 + d.dirs.len() as u16,
                    unique: unique(path),
                    ads: ad,
                }),
            );
            for f in &d.files {
                let full = join(path, f);
                let p = self
                    .placed
                    .get(&full)
                    .ok_or_else(|| Error::MissingFile(full.clone()))?;
                let mut ads = Vec::new();
                let (mut block, mut left) = (p.block, p.size);
                while left > 0 {
                    let len = left.min(MAX_EXTENT);
                    ads.extend(long_ad(len as u32, block, 0, 0));
                    block += len.div_ceil(SECTOR as u64) as u32;
                    left -= len;
                }
                put(
                    icb[&full],
                    &self.file_entry(&Entry {
                        block: icb[&full],
                        file_type: 5,
                        long_ads: true,
                        size: p.size,
                        links: 1,
                        unique: unique(&full),
                        ads,
                    }),
                );
            }
        }
        Ok(out)
    }

    /// Voce estesa di un file o di una cartella (Extended File Entry).
    fn file_entry(&self, e: &Entry) -> Vec<u8> {
        let mut d = Desc::new();
        // ICB tag: strategia 4, una sola voce.
        d.u32(0).u16(4).u16(0).u16(1).u8(0).u8(e.file_type);
        d.zeros(6).u16(u16::from(e.long_ads));
        d.u32(u32::MAX).u32(u32::MAX);
        // Lettura ed esecuzione per tutti.
        d.u32(5 | (5 << 5) | (5 << 10));
        d.u16(e.links).u8(0).u8(0).u32(0);
        d.u64(e.size).u64(e.size);
        d.u64(e.size.div_ceil(SECTOR as u64));
        for _ in 0..4 {
            d.bytes(&timestamp(self.time));
        }
        d.u32(1).u32(0).zeros(16).zeros(16);
        d.bytes(&implementation_id());
        d.u64(u64::from(e.unique));
        d.u32(0).u32(e.ads.len() as u32).bytes(&e.ads);
        d.finish(266, e.block)
    }

    fn metadata_file_entry(&self, block: u32, file_type: u8) -> Vec<u8> {
        let size = u64::from(self.metadata_blocks) * SECTOR as u64;
        let mut ads = (size as u32).to_le_bytes().to_vec();
        ads.extend((block + CLUSTER).to_le_bytes());
        self.file_entry(&Entry {
            block,
            file_type,
            long_ads: false,
            size,
            links: 0,
            unique: 0,
            ads,
        })
    }

    fn file_set(&self, root_icb: u32) -> Vec<u8> {
        let mut d = Desc::new();
        d.bytes(&timestamp(self.time));
        d.u16(3).u16(3).u32(1).u32(1).u32(0).u32(0);
        d.bytes(&charspec()).dstring(&self.label, 128);
        d.bytes(&charspec()).dstring(&self.label, 32);
        d.zeros(32).zeros(32);
        d.bytes(&long_ad(SECTOR as u32, root_icb, 1, 0));
        d.bytes(&domain_id()).zeros(16).zeros(16).zeros(32);
        d.finish(256, 0)
    }

    fn integrity(&self, partition_len: u32) -> Vec<u8> {
        let files: usize = self.dirs.values().map(|d| d.files.len()).sum();
        let mut d = Desc::new();
        d.bytes(&timestamp(self.time)).u32(1).zeros(8);
        // Prossimo numero unico libero.
        d.u64(u64::from(16 + self.metadata_blocks)).zeros(24);
        d.u32(2).u32(46);
        d.u32(0).u32(0);
        d.u32(partition_len).u32(self.metadata_blocks);
        d.bytes(&implementation_id());
        d.u32(files as u32).u32(self.dirs.len() as u32);
        d.u16(UDF_REVISION).u16(UDF_REVISION).u16(UDF_REVISION);
        d.finish(9, INTEGRITY)
    }

    /// I sei descrittori di volume, a partire dal settore indicato.
    fn volume_descriptors(&self, at: u32, partition_len: u32, mirror: u32) -> [Vec<u8>; 6] {
        let secs = self
            .time
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let set_id = format!("{:08X}bdking", secs as u32);

        let mut primary = Desc::new();
        primary.u32(1).u32(0).dstring(&self.label, 32);
        primary.u16(1).u16(1).u16(2).u16(2).u32(1).u32(1);
        primary.dstring(&set_id, 128);
        primary.bytes(&charspec()).bytes(&charspec());
        primary.zeros(8).zeros(8).zeros(32);
        primary
            .bytes(&timestamp(self.time))
            .bytes(&implementation_id());
        primary.zeros(64).u32(0).u16(0).zeros(22);

        let mut implementation = Desc::new();
        implementation.u32(2).bytes(&udf_id("*UDF LV Info"));
        implementation
            .bytes(&charspec())
            .dstring(&self.label, 128)
            .zeros(36 * 3)
            .bytes(&implementation_id())
            .zeros(128);

        let mut partition = Desc::new();
        partition.u32(3).u16(1).u16(0);
        partition.bytes(&regid("+NSR03", &[])).zeros(128);
        partition.u32(1).u32(PARTITION).u32(partition_len);
        partition.bytes(&implementation_id()).zeros(128 + 156);

        let mut logical = Desc::new();
        logical.u32(4).bytes(&charspec()).dstring(&self.label, 128);
        logical.u32(SECTOR as u32).bytes(&domain_id());
        logical.bytes(&long_ad(SECTOR as u32, 0, 1, 0));
        logical.u32(6 + 64).u32(2);
        logical.bytes(&implementation_id()).zeros(128);
        logical.u32(4 * SECTOR as u32).u32(INTEGRITY);
        // Mappa 0: partizione fisica. Mappa 1: partizione metadati.
        logical.u8(1).u8(6).u16(1).u16(0);
        logical.u8(2).u8(64).u16(0);
        logical.bytes(&udf_id("*UDF Metadata Partition"));
        logical.u16(1).u16(0).u32(0).u32(mirror).u32(u32::MAX);
        logical.u32(CLUSTER).u16(CLUSTER as u16).u8(1).zeros(5);

        let mut unallocated = Desc::new();
        unallocated.u32(5).u32(0);

        [
            primary.finish(1, at),
            implementation.finish(4, at + 1),
            partition.finish(5, at + 2),
            logical.finish(6, at + 3),
            unallocated.finish(7, at + 4),
            terminator(at + 5),
        ]
    }
}

impl<W: Write + Seek> Write for IsoWriter<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let Some((_, _, size)) = &mut self.current else {
            return Err(std::io::Error::other("nessun file iniziato"));
        };
        let n = self.out.write(buf)?;
        *size += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.out.flush()
    }
}

struct Entry {
    block: u32,
    file_type: u8,
    long_ads: bool,
    size: u64,
    links: u16,
    unique: u32,
    ads: Vec<u8>,
}

// ---- Mattoni di ECMA-167 ----

/// Descrittore in costruzione, senza i 16 byte del tag iniziale.
struct Desc(Vec<u8>);

impl Desc {
    fn new() -> Self {
        Self(Vec::with_capacity(512))
    }
    fn bytes(&mut self, b: &[u8]) -> &mut Self {
        self.0.extend_from_slice(b);
        self
    }
    fn zeros(&mut self, n: usize) -> &mut Self {
        self.0.resize(self.0.len() + n, 0);
        self
    }
    fn u8(&mut self, v: u8) -> &mut Self {
        self.bytes(&[v])
    }
    fn u16(&mut self, v: u16) -> &mut Self {
        self.bytes(&v.to_le_bytes())
    }
    fn u32(&mut self, v: u32) -> &mut Self {
        self.bytes(&v.to_le_bytes())
    }
    fn u64(&mut self, v: u64) -> &mut Self {
        self.bytes(&v.to_le_bytes())
    }
    /// Testo a lunghezza fissa: l'ultimo byte dice quanti sono usati.
    fn dstring(&mut self, s: &str, len: usize) -> &mut Self {
        let mut text: String = s.to_string();
        while cs0(&text).len() > len - 1 {
            text.pop();
        }
        let mut b = cs0(&text);
        let used = b.len() as u8;
        b.resize(len - 1, 0);
        b.push(used);
        self.bytes(&b)
    }
    fn finish(&self, id: u16, location: u32) -> Vec<u8> {
        tagged(id, location, &self.0)
    }
}

/// Aggiunge il tag con somma di controllo e CRC.
fn tagged(id: u16, location: u32, body: &[u8]) -> Vec<u8> {
    let mut t = Vec::with_capacity(16 + body.len());
    t.extend(id.to_le_bytes());
    t.extend(3u16.to_le_bytes());
    t.extend([0, 0]);
    t.extend(1u16.to_le_bytes());
    t.extend(crc16(body).to_le_bytes());
    t.extend((body.len() as u16).to_le_bytes());
    t.extend(location.to_le_bytes());
    t[4] = t.iter().fold(0u8, |a, b| a.wrapping_add(*b));
    t.extend_from_slice(body);
    t
}

fn crc16(data: &[u8]) -> u16 {
    data.iter().fold(0, |mut crc, b| {
        crc ^= u16::from(*b) << 8;
        for _ in 0..8 {
            crc = (crc << 1) ^ if crc & 0x8000 != 0 { 0x1021 } else { 0 };
        }
        crc
    })
}

/// Testo "OSTA Compressed Unicode": 1 o 2 byte per carattere.
fn cs0(s: &str) -> Vec<u8> {
    if s.is_empty() {
        return Vec::new();
    }
    if s.chars().all(|c| u32::from(c) < 256) {
        std::iter::once(8)
            .chain(s.chars().map(|c| u32::from(c) as u8))
            .collect()
    } else {
        std::iter::once(16)
            .chain(s.encode_utf16().flat_map(u16::to_be_bytes))
            .collect()
    }
}

fn charspec() -> [u8; 64] {
    let mut c = [0u8; 64];
    let name = b"OSTA Compressed Unicode";
    c[1..1 + name.len()].copy_from_slice(name);
    c
}

fn regid(id: &str, suffix: &[u8]) -> [u8; 32] {
    let mut r = [0u8; 32];
    r[1..1 + id.len()].copy_from_slice(id.as_bytes());
    r[24..24 + suffix.len()].copy_from_slice(suffix);
    r
}

fn udf_id(id: &str) -> [u8; 32] {
    regid(id, &UDF_REVISION.to_le_bytes())
}

fn domain_id() -> [u8; 32] {
    udf_id("*OSTA UDF Compliant")
}

fn implementation_id() -> [u8; 32] {
    regid("*bdking", &[])
}

fn long_ad(len: u32, block: u32, partition: u16, unique: u32) -> [u8; 16] {
    let mut a = [0u8; 16];
    a[..4].copy_from_slice(&len.to_le_bytes());
    a[4..8].copy_from_slice(&block.to_le_bytes());
    a[8..10].copy_from_slice(&partition.to_le_bytes());
    a[12..].copy_from_slice(&unique.to_le_bytes());
    a
}

fn fid_len(name: usize) -> usize {
    (38 + name).next_multiple_of(4)
}

fn file_identifier(
    name: Option<&str>,
    icb: u32,
    unique: u32,
    characteristics: u8,
    location: u32,
) -> Vec<u8> {
    let id = cs0(name.unwrap_or(""));
    let mut d = Desc::new();
    d.u16(1).u8(characteristics).u8(id.len() as u8);
    d.bytes(&long_ad(SECTOR as u32, icb, 1, unique));
    d.u16(0).bytes(&id);
    let pad = fid_len(id.len()) - 38 - id.len();
    d.zeros(pad);
    d.finish(257, location)
}

fn terminator(location: u32) -> Vec<u8> {
    tagged(8, location, &[0; 496])
}

fn anchor(location: u32, reserve: u32) -> Vec<u8> {
    let mut d = Desc::new();
    d.u32(16 * SECTOR as u32).u32(MAIN_VDS);
    d.u32(16 * SECTOR as u32).u32(reserve);
    d.zeros(480);
    d.finish(2, location)
}

/// Data e ora UTC.
fn timestamp(t: SystemTime) -> [u8; 12] {
    let secs = t
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // Dai giorni alla data (algoritmo "civil from days" di Howard Hinnant).
    let z = secs / 86_400 + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    let mut b = [0u8; 12];
    b[..2].copy_from_slice(&0x1000u16.to_le_bytes());
    b[2..4].copy_from_slice(&(year as u16).to_le_bytes());
    b[4] = month as u8;
    b[5] = day as u8;
    b[6] = (secs / 3600 % 24) as u8;
    b[7] = (secs / 60 % 60) as u8;
    b[8] = (secs % 60) as u8;
    b
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::time::Duration;

    #[test]
    fn descriptor_sizes_match_the_standard() {
        let w = IsoWriter::new(Cursor::new(Vec::new()), "DISCO", [], []).unwrap();
        let v = w.volume_descriptors(32, 1000, 900);
        assert_eq!(v[0].len(), 512);
        assert_eq!(v[1].len(), 512);
        assert_eq!(v[2].len(), 512);
        assert_eq!(v[3].len(), 440 + 70);
        assert_eq!(v[4].len(), 24);
        assert_eq!(v[5].len(), 512);
        assert_eq!(w.file_set(2).len(), 512);
        assert_eq!(w.metadata_file_entry(0, 250).len(), 216 + 8);
        assert_eq!(w.integrity(1000).len(), 80 + 16 + 46);
        assert_eq!(anchor(256, 1).len(), 512);
    }

    #[test]
    fn dates() {
        // 2026-12-22 10:12:15 UTC.
        let t = timestamp(SystemTime::UNIX_EPOCH + Duration::from_secs(1_797_934_335));
        assert_eq!(u16::from_le_bytes([t[2], t[3]]), 2026);
        assert_eq!(t[4..9], [12, 22, 10, 12, 15]);
    }

    #[test]
    fn rejects_unplanned_and_missing_files() {
        let new = || {
            IsoWriter::new(Cursor::new(Vec::new()), "X", [], ["BDMV/a.bin".to_string()]).unwrap()
        };
        assert!(matches!(
            new().start_file("BDMV/b.bin"),
            Err(Error::UnknownFile(_))
        ));
        assert!(matches!(new().finish(), Err(Error::MissingFile(_))));
    }

    #[test]
    fn image_is_whole_clusters_with_anchors() {
        let mut w =
            IsoWriter::new(Cursor::new(Vec::new()), "X", [], ["A/f.bin".to_string()]).unwrap();
        w.start_file("A/f.bin").unwrap();
        w.write_all(&[7; 5000]).unwrap();
        w.end_file().unwrap();
        let mut img = Cursor::new(Vec::new());
        std::mem::swap(&mut w.out, &mut img);
        w.out = img;
        let size = w.finish().unwrap();
        assert_eq!(size % (32 * 2048), 0);
    }
}
