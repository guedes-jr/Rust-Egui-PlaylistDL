# Playlist DL

Baixa **playlists, álbuns e faixas do Deezer, Spotify e YouTube**. O serviço é reconhecido pelo próprio link.

- **Deezer e Spotify**: o áudio deles é protegido (DRM), então cada faixa é procurada em fontes públicas, nesta ordem: **YouTube Music** (áudio oficial, com álbum), **YouTube** e, como último recurso, **SoundCloud**. O melhor resultado é escolhido por uma nota (título, artista, duração, álbum, fonte, canal oficial; versões ao vivo, cover, remix e regravações são penalizadas).
- **YouTube e YouTube Music** (vídeo, playlist, álbum): baixados direto, sem busca.
- Saída em **MP3, M4A, Opus ou FLAC**, com título, artista, álbum, número, **capa** e **letra** (mais um `.lrc` sincronizado ao lado).

Tem o **app com interface** (`playlist-dl`) e a **linha de comando** (`playlist-dl-cli`).

## Download

Os instaladores ficam na página **[Releases](https://github.com/guedes-jr/Rust-Egui-PlaylistDL/releases/latest)**:

| Sistema | Arquivo | Como instalar |
|---|---|---|
| **Windows** 10/11 (64 bits) | `PlaylistDL-<versão>-windows-x64-setup.exe` | Abra o arquivo e siga o instalador. Ele já inclui ffmpeg, yt-dlp e deno e não pede senha de administrador. Se aparecer "O Windows protegeu o computador", clique em **Mais informações → Executar assim mesmo**. |
| **macOS** com chip Apple (M1–M4) | `Playlist-DL-<versão>-macos-arm64.dmg` | Abra o `.dmg` e arraste o app para **Aplicativos**. Na primeira vez, clique com o botão direito no app e escolha **Abrir**. Depois instale o ffmpeg, o yt-dlp e o deno: `brew install ffmpeg yt-dlp deno`. |
| **Linux** Ubuntu/Debian (64 bits) | `playlist-dl_<versão>-1_amd64.deb` | `sudo apt install ./playlist-dl_<versão>-1_amd64.deb` |

Os instaladores são gerados pelo GitHub Actions ([`.github/workflows/release.yml`](.github/workflows/release.yml)) a cada versão publicada (tag `v*`). Para compilar você mesmo, veja [Compilar e empacotar](#compilar-e-empacotar).

## Links aceitos

| Serviço | Exemplos |
|---|---|
| Deezer | `deezer.com/.../playlist/…`, `/album/…`, `/track/…`, `link.deezer.com/s/…` |
| Spotify | `open.spotify.com/playlist/…`, `/album/…`, `/track/…`, `spotify:playlist:…`, `spotify.link/…` |
| YouTube | `youtube.com/watch?v=…`, `youtu.be/…`, `youtube.com/playlist?list=…`, `music.youtube.com/…` |

O Spotify é lido pela página pública de *embed* (sem login). Ela não traz álbum e capa de cada faixa de playlist: esses dados são completados pela busca do Deezer quando a duração confere. O mesmo vale para vídeos do YouTube.

## Lista de playlists (fila)

Cole vários links **um por linha** (no app, botão ☰; na CLI, `--file lista.txt`). Linhas com `#` são comentários; anotações ao lado do link ("OK", "Baixando"…) são ignoradas e links repetidos entram uma vez só. Os links são lidos 6 de cada vez, com progresso na tela (dá para cancelar).

- Cada playlist/álbum vai para **a sua própria pasta**, com numeração e `.m3u8` próprios.
- Links de faixas avulsas vão juntos para `Faixas avulsas/`.
- Um link com problema vira um aviso; os outros seguem.

## App

- **Ver lista** carrega as faixas para você marcar quais baixar; **Simular** mostra o vídeo escolhido; **Baixar** salva (só as marcadas, se desmarcou alguma).
- Barra de progresso por faixa, nota do vídeo, filtros (Pendentes, Prontas, Falhas), filtro por lista da fila e busca.
- Clique direito numa faixa: abrir o vídeo, abrir a página da faixa, copiar link ou erro.
- **Tentar falhas de novo**, **Baixar agora** (depois de simular), recentes, tema claro/escuro, notificação ao terminar.
- Configurações: formato, qualidade, letras, volume uniforme, downloads simultâneos, nota mínima, idioma, yt-dlp (**Instalar** / **Atualizar**).

## Fontes de busca

| Fonte | Quando | Como |
|---|---|---|
| YouTube Music | primeiro | API de busca do próprio site (sem login): traz artista, álbum e duração |
| YouTube | quando o YouTube Music não acha algo muito bom (nota ≥ 90) | busca do yt-dlp |
| SoundCloud | quando nada passa da nota mínima, **ou quando o YouTube bloqueia** | busca do yt-dlp; qualidade costuma ser menor (−5 na nota) |

Em Configurações → **Fontes de busca** cada uma pode ser ligada/desligada (CLI: `--no-ytmusic`, `--no-soundcloud`). A janela "Trocar vídeo" mostra a fonte de cada candidato.

**Sessão do navegador (opcional):** quando o YouTube pede "confirme que você não é um robô", usar o login do YouTube do navegador costuma resolver (Configurações → Sessão do navegador; CLI: `--cookies-from-browser chrome`). Os cookies ficam no computador, mas o YouTube pode notar downloads automáticos na conta.

## Listas grandes: bloqueio do YouTube e espaço em disco

Depois de algumas centenas de downloads seguidos, o YouTube começa a recusar ("The page needs to be reloaded", "confirm you're not a bot"). O app reconhece isso, tenta a faixa no **SoundCloud**; se não achar, **pausa todos os downloads** (3, depois 10, depois 20 minutos), mostra a contagem regressiva e **tenta as mesmas faixas de novo**, sem marcá-las como falha. Para evitar o bloqueio há uma **pausa entre downloads** (padrão 3 s, em Configurações ou `--pause` na CLI); menos downloads simultâneos também ajudam.

Se o disco ficar com menos de 1 GB livre, os downloads esperam até haver espaço.

Cada faixa é baixada com nome temporário e só vira o arquivo final quando termina: fechar o app no meio não deixa música cortada. Arquivos que já existem são conferidos (duração e tamanho); os cortados são baixados de novo.

## Ouvir enquanto baixa

Toda faixa já baixada mostra **▶** no lugar do número (ou dê clique duplo na linha). A barra do player tem capa, ⏮ ⏯ ⏭ ⏹, posição (clique para avançar/voltar) e volume. Ao terminar uma faixa, toca a próxima já baixada; se ela ainda estiver baixando, espera por ela. Usa o `ffplay`, que vem com o ffmpeg.

## Músicas repetidas entre listas

Se a mesma música (mesmo ID no serviço) está em várias listas da fila, ela é **baixada uma vez** e **copiada** para as outras pastas, com número da faixa e playlist ajustados. Na tela aparece "✔ Copiada de <lista>".

## Continuar um download interrompido

Ao começar um download, a fila (links, seleção e vídeos trocados) é guardada. Se o app fechar no meio ou você cancelar, ao abrir de novo aparece **Continuar a fila**: baixa só o que falta. Na CLI basta rodar o mesmo comando de novo.

## Só os arquivos de áudio

Em Configurações → **Arquivos salvos**: "Só os arquivos de áudio" não cria `.lrc`, `.m3u8`, `busca.log` nem `falhas.txt` (cada um também pode ser ligado/desligado). O formato (MP3, M4A, Opus, FLAC) pode ser trocado direto na tela principal. Na CLI: `--only-audio`, `--no-lrc`, `--no-m3u`, `--no-logs`.

## Trocar o vídeo de uma faixa

Se a nota escolheu o vídeo errado (ou uma faixa falhou por falta de vídeo confiável), clique em **⇄** na coluna Nota, ou clique com o botão direito na faixa → **Trocar vídeo…**. A janela mostra todos os candidatos da busca com nota, canal, duração (e a diferença para a original); o motivo da nota aparece ao passar o mouse. Também dá para colar um link do YouTube.

- Depois de um download: só aquela faixa é baixada de novo e o arquivo é substituído.
- Na simulação ou em "Ver lista": a escolha fica guardada e é usada no próximo **Baixar**.
- Faixas sem candidatos guardados (já existiam, vieram de link direto) fazem a busca na hora.

Na CLI: `--alternatives` lista os candidatos de cada faixa e `--use N=LINK` força o vídeo da faixa N.

## CLI

```bash
playlist-dl-cli "https://open.spotify.com/playlist/..."           # baixa tudo
playlist-dl-cli -f minhas-playlists.txt                            # um link por linha
playlist-dl-cli https://www.deezer.com/album/302127 --list          # só lista
playlist-dl-cli LINK --only 1,4,7-8 --format flac
playlist-dl-cli LINK --format opus -q 160 --normalize --no-lyrics
playlist-dl-cli LINK1 LINK2 --dry-run                              # só simula
playlist-dl-cli LINK --dry-run --alternatives                      # mostra os candidatos
playlist-dl-cli LINK --only 3 --use 3=https://youtu.be/xxxx        # troca o vídeo da faixa 3
```

Opções: `-o` pasta, `--format` mp3/m4a/opus/flac, `-q` kbps, `--no-lyrics`, `--normalize`, `--only-audio`, `--no-lrc`, `--no-m3u`, `--no-logs`, `--pause` segundos, `-j` downloads simultâneos, `--candidates`, `--min-score`, `--lang`, `--limit`, `--yt-dlp`.

## Onde os arquivos ficam

`~/Música/Playlists/` (muda em Configurações ou com `-o`):

- playlists: `Deezer - <nome>/`, `Spotify - <nome>/`, `YouTube - <nome>/` com `01 - Artista - Título.mp3` e `<nome>.m3u8`
- álbuns: `<Artista> - <Álbum>/`
- faixas avulsas: `Faixas avulsas/Artista - Título.mp3`

Cada pasta recebe `busca.log` (candidatos, notas, letras) e `falhas.txt`. Rodar de novo pula o que já existe e completa as tags de arquivos interrompidos.

## Estrutura do código

| Pasta | O que é |
|---|---|
| `core/src/sources/` | Leitura dos links: `deezer.rs`, `spotify.rs`, `youtube.rs`, fila em `mod.rs` |
| `core/src/` | `pipeline.rs` (fluxo), `score.rs` (nota), `youtube.rs` (yt-dlp), `tags.rs`, `lyrics.rs` |
| `cli/` | Linha de comando |
| `app/` | Interface (egui) |
| `packaging/` | Atalho do menu e ícone |

## Compilar e empacotar

Os arquivos de compilação ficam fora do projeto, em `~/.cache/playlist-dl/target` (veja `.cargo/config.toml`).

```bash
cargo build --release --workspace
cargo deb -p playlist-dl --no-build -o dist/
sudo apt install ./dist/playlist-dl_0.6.0-1_amd64.deb
```

Requisitos: `ffmpeg`, `yt-dlp` recente (o app instala) e, para o YouTube atual, `deno` ou `nodejs`.

### Windows

Num Windows 10/11 com o [Rust](https://rustup.rs) instalado:

```powershell
cargo build --release -p playlist-dl -p playlist-dl-cli
```

O instalador completo, com ffmpeg, yt-dlp e deno, é montado pelo GitHub Actions com o [Inno Setup](https://jrsoftware.org/isinfo.php) a partir de [`packaging/windows/playlist-dl.iss`](packaging/windows/playlist-dl.iss).

### macOS (Apple Silicon)

No Terminal do Mac, dentro da pasta do projeto:

```bash
bash build-macos.sh
```

Na primeira vez, o script instala o que falta: as Ferramentas de Linha de Comando da Apple, o Homebrew, o ffmpeg, o yt-dlp, o deno e o Rust. Depois compila, instala `Playlist DL.app` em Aplicativos e cria `dist/Playlist-DL-<versão>-macos-arm64.dmg`. O app compilado no próprio Mac abre sem aviso. O `.dmg` copiado para outro Mac mostra "desenvolvedor não identificado" na primeira vez: clique com o botão direito no app e escolha **Abrir**.

## Testes automáticos da interface

`PLAYLIST_DL_AUTOSTART=<links>`, `PLAYLIST_DL_MODE=load|simulate|download`, `PLAYLIST_DL_OUTPUT=<pasta>`, `PLAYLIST_DL_SCREENSHOT=<arquivo.png>`, `PLAYLIST_DL_SCREENSHOT_AT=<segundos>`, `PLAYLIST_DL_SWAP=<n>` (abre Trocar vídeo da faixa n), `PLAYLIST_DL_SWAP_PICK=<k>` (escolhe o candidato k), `PLAYLIST_DL_RESUME=1` (clica em Continuar a fila), `PLAYLIST_DL_PLAY=<n>`, `PLAYLIST_DL_VOLUME=<0-100>`, `PLAYLIST_DL_SEEK_END=<s>`.

Use para uso pessoal e respeite os termos dos serviços e os direitos autorais.
