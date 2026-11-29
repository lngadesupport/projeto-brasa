# ASHEN FALL Launcher

Launcher de desktop para Windows construído em Rust puro: interface egui/eframe, renderização WGPU e backend nativo. Não usa React, TypeScript, JavaScript, Node, Tauri ou WebView.

## Requisitos de desenvolvimento
- Windows 10/11 x64
- Rust stable (toolchain MSVC)
- Visual Studio Build Tools com C++ build tools e Windows SDK
- Runtime WebView2 não é necessário (a interface não é web)

## Executar em desenvolvimento
```powershell
cd launcher
cargo run
```

## Compilar executável
```powershell
cargo build --release
```
O binário fica em `target/release/ashen-fall-launcher.exe`. O perfil release habilita otimização, LTO thin, um codegen unit e strip symbols.

## Gerar uma publicação do jogo
```powershell
cargo run --release --manifest-path patch-builder/Cargo.toml -- --input "C:\Builds\AshenFall" --output "C:\Builds\ashen-publish" --version "1.0.0" --base-url "https://cdn.seudominio.com/ashen/chunks"
```
O patch-builder cria `manifest.json`, `publish-report.json` e `chunks/<BLAKE3>.zst`. Ele usa FastCDC 2020 (content-defined chunking), BLAKE3 e Zstandard; os objetos de chunks antigos não referenciados não são apagados automaticamente do diretório de publicação. Publique o manifesto e a pasta `chunks/` em um host HTTPS estático.

Parâmetros opcionais:
- `--min-chunk-size 65536`
- `--average-chunk-size 262144`
- `--max-chunk-size 1048576`
- `--compression-level 8`

## Logo original do jogo
O repositório inicial estava vazio e não continha o asset da logo. O launcher tenta carregar `assets/ashen-fall-logo.png` sem filtros, efeitos ou alteração de proporção. Até o asset oficial ser adicionado, a área da logo mostra apenas um aviso de ausência; nenhuma arte substituta é desenhada como se fosse a logo original.

## Arquitetura
- GUI nativa Rust com egui/eframe e WGPU.
- Tokio para rede e tarefas assíncronas; Rayon para hashing paralelo de chunks locais.
- FastCDC 2020 para manter limites de chunk estáveis quando bytes são inseridos ou removidos.
- Até oito downloads concorrentes; reconstrução em streaming para arquivo temporário, mantendo apenas blocos limitados em memória.
- Primeira instalação suportada: defina uma pasta de destino (pode ainda não existir), configure o manifesto HTTPS e use INSTALAR JOGO.
- BLAKE3 para integridade; Zstandard para compressão.
- memmap2 para mapear arquivos grandes durante a verificação.
- SQLite em WAL para configurações e registros de chunks validados.
- Jogo local é iniciado sem consultar servidor; falhas de conexão afetam apenas atualização.

## Segurança e limites da versão atual
O cliente exige HTTPS, valida schema/paths/tamanhos e revalida BLAKE3 de cada bloco antes de reconstruir arquivos por gravação temporária e substituição com backup. O hash prova integridade do conteúdo, mas não prova autoria do manifesto. Antes de distribuição pública, fixe uma chave pública Ed25519 no launcher e assine/verifique manifestos, além de executar testes de atualização/recovery em Windows com cópias reais das builds. O nome do executável é detectado por nomes conhecidos e fallback para .exe até quatro níveis dentro da pasta selecionada.