# win-mac-UI

Programa leve em Rust que traz elementos do macOS para o Windows 11. Tudo é um único executável, sem instalador, e cada parte pode ser ligada, desligada e ajustada em uma tela de configurações.

Nada é injetado no Windows nem nos outros programas. Ao fechar, a barra de tarefas, os botões das janelas, o cursor e as teclas voltam ao normal.

## O que tem

| Parte | O que faz |
| :--- | :--- |
| **Dock** | Ícones com ampliação, indicadores, itens fixados e desfoque; oculta a barra de tarefas |
| **Barra superior** | Nome e menus do programa ativo, relógio, rede, volume, bateria e botão da área de trabalho |
| **Central de Controle** | Wi-Fi, Bluetooth, modo escuro, telas, brilho e som; abre em rede, volume ou bateria |
| **Botões das janelas** | Vermelho, amarelo e verde sobre os botões originais, com lista de exceções (AutoCAD e Civil 3D por padrão) |
| **Spotlight** | Busca de programas e arquivos pela tecla Windows |
| **Mission Control** | Todas as janelas lado a lado, ao vivo, com Win+Tab |
| **Cursor** | Cursor no estilo do Mac, em três tamanhos |

## Atalhos

| Tecla | Ação |
| :--- | :--- |
| Windows | Abre e fecha o Spotlight |
| Win+Tab | Abre e fecha o Mission Control |
| Ctrl+Esc | Menu Iniciar |

Os dois primeiros podem ser trocados nos ajustes. As outras combinações com a tecla Windows não mudam.

## Compilar

Requisitos: Windows 11 (64 bits) e [Rust](https://rustup.rs) 1.80 ou mais novo, com MSVC ou GNU.

```powershell
powershell -ExecutionPolicy Bypass -File .\scripts\compilar.ps1 -Cursores
```

O script compila, copia o resultado para `dist\` e, com `-Cursores`, baixa os cursores do projeto [apple_cursor](https://github.com/ful1e5/apple_cursor). Depois, abra `dist\mac-dock.exe`.

Se o compilador for o GNU e a pasta tiver acento no nome, a ligação falha. Nesse caso, copie `.cargo\config.exemplo.toml` para `.cargo\config.toml` e aponte `target-dir` para um caminho sem acentos.

## Usar

- Abrir o programa de novo mostra os **Ajustes**.
- `mac-dock.exe --sair` encerra e devolve a barra de tarefas.
- As configurações ficam em `config.toml`, ao lado do executável.
- Para trocar o ícone de um programa, coloque um PNG em `icones\<nome do exe>.png` ou use o botão direito na dock.

## Wallpapers

O pacote traz quatro papéis de parede animados na pasta `wallpapers`, ao lado do executável:

- **3D Swords** e **Katana Ink** — páginas HTML interativas
- **Arknights Endfield: Foundation of the Void** e **Hakurei Reimu Ripples** — vídeos

Em Ajustes, escolha a página ou o vídeo nessa pasta. Os wallpapers são de outros autores; as fontes e os créditos estão em [recursos/wallpapers/ORIGEM.txt](recursos/wallpapers/ORIGEM.txt). O workflow de release copia a pasta para `dist\wallpapers`.

## Organização do código

| Arquivo | Conteúdo |
| :--- | :--- |
| `src/main.rs` | Início, laço principal e encerramento |
| `src/config.rs`, `src/settings.rs` | Configurações e a tela de ajustes |
| `src/gfx.rs`, `src/util.rs` | Desenho (Direct2D e Windows.UI.Composition) e utilitários |
| `src/apps.rs` | Janelas, programas e ícones |
| `src/dock.rs`, `src/taskbar.rs` | Dock e barra de tarefas |
| `src/bar.rs`, `src/status.rs`, `src/menus.rs` | Barra superior, dados do sistema e menus |
| `src/control.rs` | Central de Controle |
| `src/buttons.rs` | Botões das janelas |
| `src/spotlight.rs`, `src/search.rs` | Spotlight e busca |
| `src/mission.rs` | Mission Control |
| `src/keys.rs` | Tecla Windows e Win+Tab |
| `src/cursor.rs` | Cursor |

Testes: `cargo test`. Um deles consulta o índice de busca e o menu Iniciar do próprio PC.

## Limitações

- Programas abertos como administrador ficam com os botões originais, e a tecla Windows volta ao normal enquanto um deles está em uso.
- O Mission Control mostra só a área de trabalho virtual atual.
- O brilho da Central de Controle vale só para a tela do notebook.
- Programas com cursor próprio, como a mira do AutoCAD, não mudam.

## Licença

[MIT](LICENSE). Os cursores não fazem parte deste repositório e têm licença própria (GPL-3.0). Este projeto não tem ligação com a Apple nem com a Microsoft; macOS, Dock, Spotlight e Mission Control são marcas da Apple.
