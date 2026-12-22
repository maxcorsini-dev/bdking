//! Crea un'immagine ISO da una cartella:
//!     cargo run -p bdr-udf --example iso_da_cartella -- CARTELLA FILE.iso

use std::error::Error;
use std::fs::File;
use std::io::BufWriter;
use std::path::Path;

use bdr_udf::IsoWriter;

fn walk(dir: &Path, prefix: &str, dirs: &mut Vec<String>, files: &mut Vec<String>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let e = e.unwrap();
        let path = format!("{prefix}{}", e.file_name().to_string_lossy());
        if e.path().is_dir() {
            dirs.push(path.clone());
            walk(&e.path(), &format!("{path}/"), dirs, files);
        } else {
            files.push(path);
        }
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().collect();
    let [_, src, out] = args.as_slice() else {
        return Err("uso: iso_da_cartella CARTELLA FILE.iso".into());
    };
    let src = Path::new(src);
    let (mut dirs, mut files) = (Vec::new(), Vec::new());
    walk(src, "", &mut dirs, &mut files);
    let file = BufWriter::with_capacity(1 << 20, File::create(out)?);
    let mut w = IsoWriter::new(file, "PROVA", dirs, files.clone())?;
    for f in &files {
        w.start_file(f)?;
        std::io::copy(&mut File::open(src.join(f))?, &mut w)?;
    }
    println!("{} byte", w.finish()?);
    Ok(())
}
