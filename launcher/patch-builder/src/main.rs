use anyhow::{Context, Result, ensure};
use clap::Parser;
use fastcdc::v2020::FastCDC;
use memmap2::Mmap;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

#[derive(Parser, Debug)]
#[command(
    name = "patch-builder",
    about = "Gera manifesto FastCDC e chunks Zstandard para o launcher ASHEN FALL"
)]
struct Args {
    #[arg(long, value_name = "DIR")]
    input: PathBuf,
    #[arg(long, value_name = "DIR")]
    output: PathBuf,
    #[arg(long)]
    version: String,
    #[arg(long)]
    base_url: String,
    #[arg(long, default_value_t = 65_536)]
    min_chunk_size: usize,
    #[arg(long, default_value_t = 262_144)]
    average_chunk_size: usize,
    #[arg(long, default_value_t = 1_048_576)]
    max_chunk_size: usize,
    #[arg(long, default_value_t = 8)]
    compression_level: i32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Chunking {
    algorithm: String,
    min_size: usize,
    average_size: usize,
    max_size: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Manifest {
    schema: u32,
    version: String,
    chunking: Chunking,
    files: Vec<FileEntry>,
    chunks: Vec<ChunkEntry>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct FileEntry {
    path: String,
    size: u64,
    chunks: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ChunkEntry {
    hash: String,
    size: u64,
    compressed_size: u64,
    url: String,
}

#[derive(Serialize)]
struct PublishReport {
    version: String,
    files: usize,
    total_chunks: usize,
    added_chunks: Vec<String>,
    retained_chunks: usize,
    no_longer_referenced_chunks: Vec<String>,
    total_compressed_bytes: u64,
    newly_written_compressed_bytes: u64,
}

fn main() -> Result<()> {
    let args = Args::parse();
    validate_args(&args)?;
    let chunks_dir = args.output.join("chunks");
    fs::create_dir_all(&chunks_dir)?;
    let canonical_input = args.input.canonicalize()?;
    let canonical_output = args.output.canonicalize()?;
    ensure!(
        !canonical_output.starts_with(&canonical_input),
        "A pasta de publicação não pode ficar dentro da build de entrada"
    );

    let previous_manifest_path = args.output.join("manifest.json");
    let previous_hashes = read_previous_hashes(&previous_manifest_path)?;
    let mut file_paths: Vec<PathBuf> = walkdir::WalkDir::new(&args.input)
        .follow_links(false)
        .into_iter()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().is_file())
        .map(|entry| entry.into_path())
        .collect();
    file_paths.sort();

    let chunking = Chunking {
        algorithm: "fastcdc-v2020".to_owned(),
        min_size: args.min_chunk_size,
        average_size: args.average_chunk_size,
        max_size: args.max_chunk_size,
    };

    let mut files = Vec::with_capacity(file_paths.len());
    let mut chunks = BTreeMap::<String, ChunkEntry>::new();
    let mut newly_written_compressed_bytes = 0u64;

    for path in file_paths {
        let relative = path
            .strip_prefix(&args.input)
            .with_context(|| format!("Caminho fora da build: {}", path.display()))?
            .to_string_lossy()
            .replace('\\', "/");

        let handle = File::open(&path).with_context(|| format!("Abrindo {}", path.display()))?;
        let metadata = handle.metadata()?;
        let mut file_chunks = Vec::new();

        if metadata.len() > 0 {
            let mapped = unsafe { Mmap::map(&handle)? };
            let ranges: Vec<(usize, usize)> = FastCDC::new(
                &mapped,
                chunking.min_size,
                chunking.average_size,
                chunking.max_size,
            )
            .map(|chunk| (chunk.offset, chunk.length))
            .collect();

            let hashes: Vec<String> = ranges
                .par_iter()
                .map(|(offset, length)| {
                    blake3::hash(&mapped[*offset..(*offset + *length)])
                        .to_hex()
                        .to_string()
                })
                .collect();

            for ((offset, length), hash) in ranges.into_iter().zip(hashes) {
                file_chunks.push(hash.clone());
                if chunks.contains_key(&hash) {
                    continue;
                }

                let raw = &mapped[offset..offset + length];
                let compressed = zstd::stream::encode_all(raw, args.compression_level)
                    .with_context(|| format!("Comprimindo chunk {hash}"))?;
                let chunk_path = chunks_dir.join(format!("{hash}.zst"));

                if !existing_chunk_is_valid(&chunk_path, &hash, length as u64) {
                    atomic_write(&chunk_path, &compressed)?;
                    newly_written_compressed_bytes =
                        newly_written_compressed_bytes.saturating_add(compressed.len() as u64);
                }

                chunks.insert(
                    hash.clone(),
                    ChunkEntry {
                        hash: hash.clone(),
                        size: length as u64,
                        compressed_size: compressed.len() as u64,
                        url: format!(
                            "{}/{}.zst",
                            args.base_url.trim_end_matches('/'),
                            hash
                        ),
                    },
                );
            }
        }

        files.push(FileEntry {
            path: relative,
            size: metadata.len(),
            chunks: file_chunks,
        });
    }

    let manifest = Manifest {
        schema: 1,
        version: args.version.clone(),
        chunking,
        files,
        chunks: chunks.into_values().collect(),
    };

    let new_hashes: HashSet<String> = manifest.chunks.iter().map(|chunk| chunk.hash.clone()).collect();
    let added_chunks: Vec<String> = new_hashes.difference(&previous_hashes).cloned().collect();
    let no_longer_referenced_chunks: Vec<String> = previous_hashes.difference(&new_hashes).cloned().collect();
    let retained_chunks = new_hashes.intersection(&previous_hashes).count();
    let total_compressed_bytes = manifest.chunks.iter().map(|chunk| chunk.compressed_size).sum();

    atomic_write(
        &args.output.join("manifest.json"),
        &serde_json::to_vec_pretty(&manifest)?,
    )?;

    let report = PublishReport {
        version: args.version,
        files: manifest.files.len(),
        total_chunks: manifest.chunks.len(),
        added_chunks,
        retained_chunks,
        no_longer_referenced_chunks,
        total_compressed_bytes,
        newly_written_compressed_bytes,
    };
    atomic_write(
        &args.output.join("publish-report.json"),
        &serde_json::to_vec_pretty(&report)?,
    )?;

    println!(
        "Publicação criada: {} arquivos, {} chunks totais, {} chunks novos, {} reutilizados.",
        report.files,
        report.total_chunks,
        report.added_chunks.len(),
        report.retained_chunks
    );
    println!("Manifesto: {}", previous_manifest_path.display());
    println!("Relatório: {}", args.output.join("publish-report.json").display());
    Ok(())
}

fn validate_args(args: &Args) -> Result<()> {
    ensure!(args.input.is_dir(), "A pasta de entrada não existe");
    ensure!(!args.version.trim().is_empty(), "Informe --version");
    let base = url::Url::parse(&args.base_url).context("--base-url inválida")?;
    ensure!(base.scheme() == "https", "--base-url precisa usar HTTPS");
    ensure!(
        args.average_chunk_size.is_power_of_two(),
        "--average-chunk-size precisa ser potência de dois"
    );
    ensure!(
        args.min_chunk_size >= 64 * 1024
            && args.min_chunk_size <= args.average_chunk_size
            && args.average_chunk_size <= args.max_chunk_size
            && args.max_chunk_size <= 8 * 1024 * 1024,
        "Tamanhos FastCDC inválidos: use min <= average <= max, entre 64 KiB e 8 MiB"
    );
    ensure!((1..=19).contains(&args.compression_level), "--compression-level precisa estar entre 1 e 19");
    Ok(())
}

fn read_previous_hashes(path: &Path) -> Result<HashSet<String>> {
    if !path.is_file() {
        return Ok(HashSet::new());
    }
    let previous: Manifest = serde_json::from_slice(&fs::read(path)?)
        .context("O manifesto anterior não pôde ser interpretado")?;
    Ok(previous.chunks.into_iter().map(|chunk| chunk.hash).collect())
}

fn existing_chunk_is_valid(path: &Path, expected_hash: &str, expected_size: u64) -> bool {
    if !path.is_file() {
        return false;
    }
    let Ok(compressed) = fs::read(path) else {
        return false;
    };
    let Ok(raw) = zstd::stream::decode_all(&compressed[..]) else {
        return false;
    };
    raw.len() as u64 == expected_size
        && blake3::hash(&raw).to_hex().as_str() == expected_hash
}

fn atomic_write(path: &Path, contents: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file_name = path.file_name().unwrap_or_default().to_string_lossy();
    let temp = path.with_file_name(format!("{file_name}.{}.tmp", std::process::id()));
    let mut output = OpenOptions::new().write(true).create(true).truncate(true).open(&temp)?;
    output.write_all(contents)?;
    output.sync_all()?;
    drop(output);

    if path.exists() {
        let backup = path.with_file_name(format!("{file_name}.{}.bak", std::process::id()));
        fs::rename(path, &backup)?;
        match fs::rename(&temp, path) {
            Ok(()) => {
                let _ = fs::remove_file(backup);
            }
            Err(error) => {
                let _ = fs::rename(backup, path);
                let _ = fs::remove_file(temp);
                return Err(error.into());
            }
        }
    } else {
        fs::rename(&temp, path)?;
    }
    Ok(())
}
