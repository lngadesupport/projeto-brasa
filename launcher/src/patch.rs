use crate::storage::Store;
use anyhow::{Context, Result, anyhow, ensure};
use fastcdc::v2020::FastCDC;
use futures_util::{StreamExt, TryStreamExt};
use memmap2::Mmap;
use rayon::prelude::*;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    fs::{self, File},
    io::Read,
    path::{Component, Path, PathBuf},
    sync::{Arc, atomic::{AtomicU64, AtomicUsize, Ordering}},
    time::Duration,
};
use tokio::{io::AsyncWriteExt, sync::{Semaphore, mpsc::UnboundedSender}};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Chunking {
    pub algorithm: String,
    pub min_size: usize,
    pub average_size: usize,
    pub max_size: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Manifest {
    pub schema: u32,
    pub version: String,
    pub chunking: Chunking,
    pub files: Vec<ManifestFile>,
    pub chunks: Vec<ManifestChunk>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ManifestFile {
    pub path: String,
    pub size: u64,
    pub chunks: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ManifestChunk {
    pub hash: String,
    pub size: u64,
    pub compressed_size: u64,
    pub url: String,
}

#[derive(Clone, Debug)]
pub struct UpdateReport {
    pub version: String,
    pub changed_files: usize,
    pub download_bytes: u64,
    pub unchanged_files: usize,
}

#[derive(Clone, Debug)]
pub struct PatchProgress {
    pub current_chunk: usize,
    pub total_chunks: usize,
    pub received_bytes: u64,
    pub total_compressed_bytes: u64,
    pub current_file: String,
}

#[derive(Clone)]
pub struct PatchEngine {
    client: Client,
    store: Arc<Store>,
}

impl PatchEngine {
    pub fn new(store: Arc<Store>) -> Result<Self> {
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(120))
            .pool_max_idle_per_host(8)
            .user_agent(concat!("ASHEN-FALL-Launcher/", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Self { client, store })
    }

    pub async fn fetch_manifest(&self, address: &str) -> Result<Manifest> {
        let url = url::Url::parse(address).context("URL do manifesto inválida")?;
        ensure!(url.scheme() == "https", "O manifesto precisa usar HTTPS");
        ensure!(url.username().is_empty() && url.password().is_none(), "Credenciais embutidas na URL não são aceitas");

        let response = self.client.get(url).send().await.context("Servidor de patches indisponível")?;
        ensure!(response.status().is_success(), "Servidor respondeu HTTP {}", response.status());
        let manifest: Manifest = response.json().await.context("JSON do manifesto inválido")?;
        validate_manifest(&manifest)?;
        Ok(manifest)
    }

    pub async fn check(&self, address: &str, install_root: &Path) -> Result<UpdateReport> {
        let manifest = self.fetch_manifest(address).await?;
        let root = install_root.canonicalize().context("A pasta do jogo não existe")?;
        ensure!(root.is_dir(), "A pasta do jogo não é um diretório");

        let chunk_map: HashMap<String, ManifestChunk> = manifest.chunks.iter()
            .cloned()
            .map(|chunk| (chunk.hash.clone(), chunk))
            .collect();
        let results: Vec<Result<(bool, HashSet<String>)>> = manifest.files.par_iter()
            .map(|entry| collect_missing_file_chunks(
                &root,
                entry,
                &manifest.chunking,
                &chunk_map,
                &self.store,
            ))
            .collect();

        let mut missing_hashes = HashSet::new();
        let mut changed_files = 0usize;
        let mut unchanged_files = 0usize;
        for result in results {
            let (matches, missing) = result?;
            if matches {
                unchanged_files += 1;
            } else {
                changed_files += 1;
            }
            missing_hashes.extend(missing);
        }

        let download_bytes = missing_hashes.iter()
            .filter_map(|hash| chunk_map.get(hash))
            .map(|chunk| chunk.compressed_size)
            .sum();

        Ok(UpdateReport {
            version: manifest.version,
            changed_files,
            download_bytes,
            unchanged_files,
        })
    }

    pub async fn install(
        &self,
        address: &str,
        install_root: &Path,
        progress_tx: UnboundedSender<PatchProgress>,
    ) -> Result<()> {
        let manifest = self.fetch_manifest(address).await?;
        let root = install_root.canonicalize().context("A pasta do jogo não existe")?;
        ensure!(root.is_dir(), "A pasta do jogo não é um diretório");

        let chunk_map: Arc<HashMap<String, ManifestChunk>> = Arc::new(
            manifest.chunks.iter().cloned().map(|chunk| (chunk.hash.clone(), chunk)).collect()
        );
        let semaphore = Arc::new(Semaphore::new(8));
        let changed: Vec<&ManifestFile> = manifest.files.iter()
            .filter_map(|entry| match local_file_matches(&root, entry, &manifest.chunking) {
                Ok(true) => None,
                Ok(false) => Some(Ok(entry)),
                Err(error) => Some(Err(error)),
            })
            .collect::<Result<Vec<_>>>()?;

        let mut planned_downloads = HashSet::new();
        for entry in &changed {
            let local = local_chunk_map(&root, entry, &manifest.chunking)?;
            for hash in entry.chunks.iter().collect::<HashSet<_>>() {
                let available_locally = local.as_ref()
                    .is_some_and(|chunks| chunks.ranges.contains_key(hash));
                if available_locally {
                    continue;
                }
                let meta = chunk_map.get(hash)
                    .ok_or_else(|| anyhow!("Chunk {hash} não está no manifesto"))?;
                if !cached_chunk_is_valid(&self.store, meta) {
                    planned_downloads.insert(hash.clone());
                }
            }
        }
        let total_chunks = planned_downloads.len();
        let total_compressed_bytes: u64 = planned_downloads.iter()
            .filter_map(|hash| chunk_map.get(hash))
            .map(|chunk| chunk.compressed_size)
            .sum();
        let received_chunks = Arc::new(AtomicUsize::new(0));
        let received_bytes = Arc::new(AtomicU64::new(0));

        for entry in changed {
            let safe_target = safe_target(&root, &entry.path)?;
            let local_chunks = local_chunk_map(&root, entry, &manifest.chunking)?;
            let client = self.client.clone();
            let cache_store = self.store.clone();
            let chunks = chunk_map.clone();
            let permits = semaphore.clone();
            let progress = progress_tx.clone();
            let chunks_done = received_chunks.clone();
            let bytes_done = received_bytes.clone();
            let current_file = entry.path.clone();

            let unique_file_chunks: HashSet<String> = entry.chunks.iter().cloned().collect();
            let downloads_needed: Vec<String> = unique_file_chunks.into_iter()
                .filter(|hash| {
                    let available_locally = local_chunks.as_ref()
                        .is_some_and(|local| local.ranges.contains_key(hash));
                    if available_locally {
                        return false;
                    }
                    chunk_map.get(hash)
                        .is_some_and(|meta| !cached_chunk_is_valid(&self.store, meta))
                })
                .collect();
            let _downloaded_hashes: Vec<String> = futures_util::stream::iter(downloads_needed)
                .map(|hash| {
                    let client = client.clone();
                    let store = cache_store.clone();
                    let chunks = chunks.clone();
                    let permits = permits.clone();
                    let progress = progress.clone();
                    let chunks_done = chunks_done.clone();
                    let bytes_done = bytes_done.clone();
                    let current_file = current_file.clone();
                    async move {
                        let _permit = permits.acquire_owned().await?;
                        let meta = chunks.get(&hash)
                            .ok_or_else(|| anyhow!("Chunk {hash} não está no manifesto"))?
                            .clone();
                        let cache_path = store.cached_chunk_path(&hash);
                        let _validated_raw = obtain_chunk(&client, &store, &cache_path, &meta).await?;
                        let completed = chunks_done.fetch_add(1, Ordering::Relaxed) + 1;
                        let received = bytes_done.fetch_add(meta.compressed_size, Ordering::Relaxed) + meta.compressed_size;
                        let _ = progress.send(PatchProgress {
                            current_chunk: completed.min(total_chunks),
                            total_chunks,
                            received_bytes: received.min(total_compressed_bytes),
                            total_compressed_bytes,
                            current_file,
                        });
                        Ok::<String, anyhow::Error>(hash)
                    }
                })
                .buffered(8)
                .try_collect()
                .await?;

            let temp_path = temporary_file_path(&safe_target);
            if temp_path.exists() {
                fs::remove_file(&temp_path)?;
            }
            let mut cleanup = TempFileCleanup::new(temp_path.clone());
            let mut output = tokio::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp_path)
                .await
                .context("Não foi possível criar arquivo temporário para a atualização")?;

            let mut assembled_size = 0u64;
            for hash in &entry.chunks {
                if let Some(local) = &local_chunks {
                    if let Some((offset, length)) = local.ranges.get(hash) {
                        let mapped = local.mmap.as_ref()
                            .ok_or_else(|| anyhow!("Mapeamento local ausente para chunk {hash}"))?;
                        let raw = &mapped[*offset..(*offset + *length)];
                        let meta = chunk_map.get(hash)
                            .ok_or_else(|| anyhow!("Chunk ausente durante reconstrução: {hash}"))?;
                        ensure!(raw.len() as u64 == meta.size, "Tamanho do chunk local divergente: {hash}");
                        ensure!(
                            blake3::hash(raw).to_hex().as_str() == *hash,
                            "Hash BLAKE3 inválido no arquivo local: {hash}"
                        );
                        output.write_all(raw).await?;
                        assembled_size = assembled_size.saturating_add(raw.len() as u64);
                        continue;
                    }
                }

                let meta = chunk_map.get(hash)
                    .ok_or_else(|| anyhow!("Chunk ausente durante reconstrução: {hash}"))?;
                let compressed_path = self.store.cached_chunk_path(hash);
                let compressed = tokio::fs::read(&compressed_path).await
                    .with_context(|| format!("Chunk validado não está no cache: {hash}"))?;
                let raw = decode_chunk(&compressed, meta.size)?;
                ensure!(
                    blake3::hash(&raw).to_hex().as_str() == *hash,
                    "Hash BLAKE3 inválido durante reconstrução: {hash}"
                );
                output.write_all(&raw).await?;
                assembled_size = assembled_size.saturating_add(raw.len() as u64);
            }

            ensure!(
                assembled_size == entry.size,
                "Tamanho reconstruído divergente para {}",
                entry.path
            );
            output.flush().await?;
            output.sync_all().await?;
            drop(output);

            atomic_replace_from_temp(&temp_path, &safe_target)?;
            cleanup.disarm();
            let _ = progress_tx.send(PatchProgress {
                current_chunk: received_chunks.load(Ordering::Relaxed).min(total_chunks),
                total_chunks,
                received_bytes: received_bytes.load(Ordering::Relaxed).min(total_compressed_bytes),
                total_compressed_bytes,
                current_file: entry.path.clone(),
            });
        }
        Ok(())
    }
}

async fn obtain_chunk(
    client: &Client,
    store: &Store,
    cache_path: &Path,
    meta: &ManifestChunk,
) -> Result<Vec<u8>> {
    if cache_path.is_file() {
        let cache_is_bounded = tokio::fs::metadata(cache_path).await
            .is_ok_and(|metadata| metadata.len() <= meta.compressed_size);
        if cache_is_bounded {
            if let Ok(compressed) = tokio::fs::read(cache_path).await {
                if let Ok(raw) = decode_chunk(&compressed, meta.size) {
                    if blake3::hash(&raw).to_hex().as_str() == meta.hash {
                        store.mark_chunk_verified(&meta.hash, meta.size)?;
                        return Ok(raw);
                    }
                }
            }
        }
        let _ = tokio::fs::remove_file(cache_path).await;
    }

    let url = url::Url::parse(&meta.url).context("URL de chunk inválida")?;
    ensure!(url.scheme() == "https", "URLs de chunks precisam usar HTTPS");
    ensure!(url.username().is_empty() && url.password().is_none(), "Credenciais embutidas na URL do chunk não são aceitas");

    let response = client.get(url).send().await.context("Falha ao conectar ao CDN")?;
    ensure!(response.status().is_success(), "Download do chunk falhou: HTTP {}", response.status());
    let mut response_stream = response.bytes_stream();
    let mut compressed = Vec::with_capacity(meta.compressed_size as usize);
    while let Some(part) = response_stream.next().await {
        let part = part.context("Falha ao receber chunk")?;
        ensure!(
            (compressed.len() + part.len()) as u64 <= meta.compressed_size,
            "Servidor enviou mais bytes que o manifesto declarou"
        );
        compressed.extend_from_slice(&part);
    }
    ensure!(
        compressed.len() as u64 == meta.compressed_size,
        "Tamanho comprimido divergente para {}",
        meta.hash
    );

    let raw = decode_chunk(&compressed, meta.size)?;
    ensure!(blake3::hash(&raw).to_hex().as_str() == meta.hash, "Hash BLAKE3 inválido para {}", meta.hash);

    let mut temp_name = OsString::from(meta.hash.as_str());
    temp_name.push(format!(".{}.tmp", std::process::id()));
    let temp = cache_path.with_file_name(temp_name);
    tokio::fs::write(&temp, &compressed).await?;
    match tokio::fs::rename(&temp, cache_path).await {
        Ok(()) => {}
        Err(_) if cache_path.is_file() => { let _ = tokio::fs::remove_file(&temp).await; }
        Err(_) => {
            tokio::fs::copy(&temp, cache_path).await?;
            tokio::fs::remove_file(&temp).await?;
        }
    }

    store.mark_chunk_verified(&meta.hash, meta.size)?;
    Ok(raw)
}

fn decode_chunk(compressed: &[u8], expected_size: u64) -> Result<Vec<u8>> {
    ensure!(expected_size <= 8 * 1024 * 1024, "Chunk excede o limite descomprimido");
    let decoder = zstd::stream::read::Decoder::new(compressed)
        .context("Chunk Zstandard inválido")?;
    let mut limited = decoder.take(expected_size.saturating_add(1));
    let mut raw = Vec::with_capacity(expected_size as usize);
    limited.read_to_end(&mut raw)?;
    ensure!(raw.len() as u64 == expected_size, "Tamanho descomprimido divergente");
    Ok(raw)
}

fn validate_manifest(manifest: &Manifest) -> Result<()> {
    ensure!(manifest.schema == 1, "Versão do manifesto não suportada");
    ensure!(!manifest.version.trim().is_empty(), "Versão do jogo ausente");
    ensure!(manifest.chunking.algorithm == "fastcdc-v2020", "Algoritmo de chunking incompatível");
    ensure!(
        manifest.chunking.min_size >= 64 * 1024
            && manifest.chunking.min_size <= manifest.chunking.average_size
            && manifest.chunking.average_size <= manifest.chunking.max_size
            && manifest.chunking.max_size <= 8 * 1024 * 1024,
        "Parâmetros de chunking fora dos limites"
    );
    let mut hashes = HashSet::new();
    let mut chunk_sizes = HashMap::new();
    for chunk in &manifest.chunks {
        ensure!(
            chunk.hash.len() == 64
                && chunk.hash.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
            "Hash BLAKE3 malformado ou não canônico"
        );
        ensure!(hashes.insert(chunk.hash.as_str()), "Chunk duplicado no manifesto");
        ensure!(
            chunk.size > 0
                && chunk.size <= manifest.chunking.max_size as u64
                && chunk.compressed_size > 0
                && chunk.compressed_size <= 10 * 1024 * 1024,
            "Chunk excede os limites de tamanho"
        );
        let url = url::Url::parse(&chunk.url).context("URL de chunk inválida")?;
        ensure!(url.scheme() == "https", "Todas as URLs de chunks devem usar HTTPS");
        chunk_sizes.insert(chunk.hash.as_str(), chunk.size);
    }
    let mut file_paths = HashSet::new();
    for file in &manifest.files {
        validate_relative_path(&file.path)?;
        ensure!(file_paths.insert(file.path.to_lowercase()), "Caminho de arquivo duplicado no manifesto");
        let mut reconstructed_size = 0u64;
        for hash in &file.chunks {
            ensure!(hashes.contains(hash.as_str()), "Arquivo referencia chunk ausente: {hash}");
            reconstructed_size = reconstructed_size.saturating_add(*chunk_sizes.get(hash.as_str()).unwrap_or(&0));
        }
        ensure!(reconstructed_size == file.size, "Soma dos chunks não corresponde ao tamanho de {}", file.path);
    }
    Ok(())
}

fn validate_relative_path(value: &str) -> Result<()> {
    let path = Path::new(value);
    ensure!(!value.trim().is_empty(), "Caminho de arquivo vazio");
    ensure!(!path.is_absolute(), "Caminho absoluto não permitido no manifesto");
    for component in path.components() {
        ensure!(matches!(component, Component::Normal(_)), "Caminho inseguro no manifesto: {value}");
    }
    Ok(())
}

fn read_target(root: &Path, relative: &str) -> Result<PathBuf> {
    validate_relative_path(relative)?;
    let target = root.join(relative);
    let mut cursor = root.to_path_buf();
    if let Some(parent) = Path::new(relative).parent() {
        for component in parent.components() {
            if let Component::Normal(part) = component {
                cursor.push(part);
                if !cursor.exists() {
                    break;
                }
                let resolved = cursor.canonicalize()?;
                ensure!(resolved.starts_with(root), "Caminho tenta sair da pasta do jogo");
                cursor = resolved;
            }
        }
    }
    Ok(target)
}

fn safe_target(root: &Path, relative: &str) -> Result<PathBuf> {
    validate_relative_path(relative)?;
    let target = root.join(relative);
    let mut cursor = root.to_path_buf();
    if let Some(parent) = Path::new(relative).parent() {
        for component in parent.components() {
            if let Component::Normal(part) = component {
                cursor.push(part);
                if cursor.exists() {
                    let resolved = cursor.canonicalize()?;
                    ensure!(resolved.starts_with(root), "Caminho tenta sair da pasta do jogo");
                    cursor = resolved;
                } else {
                    fs::create_dir(&cursor).or_else(|error| {
                        if error.kind() == std::io::ErrorKind::AlreadyExists { Ok(()) } else { Err(error) }
                    })?;
                }
            }
        }
    }
    Ok(target)
}

struct LocalChunkMap {
    size: u64,
    mmap: Option<Mmap>,
    ordered_hashes: Vec<String>,
    ranges: HashMap<String, (usize, usize)>,
}

fn local_chunk_map(
    root: &Path,
    file: &ManifestFile,
    chunking: &Chunking,
) -> Result<Option<LocalChunkMap>> {
    let target = read_target(root, &file.path)?;
    if !target.is_file() {
        return Ok(None);
    }

    let metadata = fs::metadata(&target)?;
    if metadata.len() == 0 {
        return Ok(Some(LocalChunkMap {
            size: 0,
            mmap: None,
            ordered_hashes: Vec::new(),
            ranges: HashMap::new(),
        }));
    }

    let handle = File::open(&target)?;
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
            blake3::hash(&mapped[*offset..(*offset + *length)]).to_hex().to_string()
        })
        .collect();

    let mut range_map = HashMap::with_capacity(hashes.len());
    for ((offset, length), hash) in ranges.iter().zip(hashes.iter()) {
        range_map.entry(hash.clone()).or_insert((*offset, *length));
    }

    Ok(Some(LocalChunkMap {
        size: metadata.len(),
        mmap: Some(mapped),
        ordered_hashes: hashes,
        ranges: range_map,
    }))
}

fn local_file_matches(root: &Path, file: &ManifestFile, chunking: &Chunking) -> Result<bool> {
    let Some(local) = local_chunk_map(root, file, chunking)? else {
        return Ok(false);
    };
    Ok(local.size == file.size && local.ordered_hashes == file.chunks)
}

fn collect_missing_file_chunks(
    root: &Path,
    file: &ManifestFile,
    chunking: &Chunking,
    chunk_map: &HashMap<String, ManifestChunk>,
    store: &Store,
) -> Result<(bool, HashSet<String>)> {
    let local = local_chunk_map(root, file, chunking)?;
    let exact_match = local.as_ref()
        .is_some_and(|chunks| chunks.size == file.size && chunks.ordered_hashes == file.chunks);
    let mut missing = HashSet::new();

    for hash in &file.chunks {
        let exists_locally = local.as_ref()
            .is_some_and(|chunks| chunks.ranges.contains_key(hash));
        if exists_locally {
            continue;
        }

        let meta = chunk_map.get(hash)
            .ok_or_else(|| anyhow!("Chunk {hash} não está no manifesto"))?;
        if !cached_chunk_is_valid(store, meta) {
            missing.insert(hash.clone());
        }
    }

    Ok((exact_match, missing))
}

fn cached_chunk_is_valid(store: &Store, meta: &ManifestChunk) -> bool {
    let path = store.cached_chunk_path(&meta.hash);
    let Ok(metadata) = fs::metadata(&path) else {
        return false;
    };
    if metadata.len() == 0 || metadata.len() > 10 * 1024 * 1024 {
        return false;
    }
    let Ok(compressed) = fs::read(path) else {
        return false;
    };
    let Ok(raw) = decode_chunk(&compressed, meta.size) else {
        return false;
    };
    blake3::hash(&raw).to_hex().as_str() == meta.hash
}

fn temporary_file_path(target: &Path) -> PathBuf {
    let mut name = target.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".ashen-{}.tmp", std::process::id()));
    target.with_file_name(name)
}

struct TempFileCleanup {
    path: PathBuf,
    armed: bool,
}

impl TempFileCleanup {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempFileCleanup {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn atomic_replace_from_temp(temp: &Path, target: &Path) -> Result<()> {
    let parent = target.parent().context("Arquivo sem diretório pai")?;
    fs::create_dir_all(parent)?;

    if target.exists() {
        let mut backup_name = target.file_name().unwrap_or_default().to_os_string();
        backup_name.push(format!(".ashen-{}.bak", std::process::id()));
        let backup = parent.join(backup_name);
        if backup.exists() {
            fs::remove_file(&backup)?;
        }
        fs::rename(target, &backup)?;
        match fs::rename(temp, target) {
            Ok(()) => {
                let _ = fs::remove_file(backup);
            }
            Err(error) => {
                let _ = fs::rename(backup, target);
                return Err(error.into());
            }
        }
    } else {
        fs::rename(temp, target)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_parent_traversal() {
        assert!(validate_relative_path("../outside.exe").is_err());
        assert!(validate_relative_path("data/../../outside.exe").is_err());
        #[cfg(windows)]
        assert!(validate_relative_path(r"..\outside.exe").is_err());
    }

    #[test]
    fn accepts_nested_relative_path() {
        assert!(validate_relative_path("Data/Maps/ashen.pak").is_ok());
    }

    #[test]
    fn rejects_oversized_manifest_chunks() {
        let hash = "a".repeat(64);
        let manifest = Manifest {
            schema: 1,
            version: "1.0.0".to_owned(),
            chunking: Chunking {
                algorithm: "fastcdc-v2020".to_owned(),
                min_size: 64 * 1024,
                average_size: 256 * 1024,
                max_size: 1024 * 1024,
            },
            files: vec![ManifestFile {
                path: "Data/file.bin".to_owned(),
                size: 1024 * 1024 + 1,
                chunks: vec![hash.clone()],
            }],
            chunks: vec![ManifestChunk {
                hash,
                size: 1024 * 1024 + 1,
                compressed_size: 1024,
                url: "https://cdn.example.com/chunk.zst".to_owned(),
            }],
        };
        assert!(validate_manifest(&manifest).is_err());
    }
}
