# ASHEN FALL Launcher

Launcher Windows com Tauri v2, React/TypeScript e backend Rust.

## Requisitos
Windows 10/11, Node.js LTS, Rust stable MSVC, Microsoft C++ Build Tools e WebView2 Runtime.

## Desenvolvimento
```powershell
cd launcher
npm install
npm run tauri dev
```

## Build
```powershell
npm run tauri build
```

## Patch builder
```powershell
cargo run --release --manifest-path patch-builder/Cargo.toml -- --input "C:\Builds\AshenFall" --output "C:\Builds\publish" --version "1.0.0" --base-url "https://cdn.example.com/ashen/chunks"
```
Publique manifest.json e chunks/ em host HTTPS. Chunks usam Zstandard e BLAKE3.

## Logo oficial
O repositório original estava vazio. Nenhuma logo foi redesenhada; o slot da interface deve receber o asset oficial quando enviado.

## Segurança
SQLite WAL. Chunks validados por BLAKE3, tamanho e caminhos relativos antes da gravação. Jogar localmente não depende do servidor. Assinatura do manifesto e testes end-to-end Windows ainda são necessários antes de distribuição pública.
