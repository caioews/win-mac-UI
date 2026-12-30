# win-mac-UI

**O visual e os gestos do macOS no Windows 11, em um único executável de 1,6 MB.**

Dock, barra de menus, Spotlight, Mission Control, Central de Controle, efeito gênio e papel de parede animado. Escrito em Rust, sem instalador, e cada parte pode ser ligada, desligada e ajustada.

![Área de trabalho com a dock, a barra superior e um papel de parede animado](docs/area-de-trabalho.webp)

### [Baixar para Windows 11](https://github.com/caioews/win-mac-UI/releases/latest)

1. Baixe o `.zip` e extraia em uma pasta sua, como Documentos.
2. Abra `mac-dock.exe`. Abrir de novo mostra os **Ajustes**.
3. Para encerrar, use **Ajustes > Windows > Sair**.

O programa não tem assinatura digital, então o Windows pode mostrar um aviso na primeira vez.

## Por que usar

- **Leve:** com a área de trabalho parada, o programa principal usou cerca de 0,1 % de um núcleo e 60 MB de memória no notebook de desenvolvimento. O papel de parede animado é um processo à parte e pausa quando está coberto.
- **Reversível:** nada é injetado no Windows nem nos outros programas. Ao fechar, a barra de tarefas, os botões das janelas, o cursor e as teclas voltam ao normal.
- **Do seu jeito:** use tudo ou só a dock. As mudanças nos Ajustes valem na hora.

## Conheça as funções

### Dock

Ícones com ampliação, nome ao passar o mouse, indicador de programa aberto, itens fixados e desfoque. Ela ocupa o lugar da barra de tarefas.

![Ícones da dock ampliando com a passagem do mouse](docs/dock.webp)

### Efeito gênio

As janelas escorrem para a dock ao minimizar.

![Janela sendo minimizada para a dock com o efeito gênio](docs/efeito-genio.webp)

### Botões das janelas

Vermelho, amarelo e verde sobre os botões originais, na mesma posição do Windows. Janelas sem foco ficam com os botões cinza, e você escolhe os programas que mantêm os originais.

![Janelas com botões vermelho, amarelo e verde](docs/janelas.webp)

### Mission Control

**Win+Tab** mostra todas as janelas lado a lado, ao vivo. Clique em uma para ir até ela.

![Mission Control com três janelas lado a lado](docs/mission-control.webp)

### Spotlight

A tecla **Windows** abre a busca de programas e arquivos.

![Spotlight com resultados da busca por paint](docs/spotlight.webp)

### Barra superior e Central de Controle

<table>
<tr>
<td width="50%"><img src="docs/menus.webp" alt="Menu do programa ativo na barra superior"></td>
<td width="50%"><img src="docs/central-de-controle.webp" alt="Central de Controle com Wi-Fi, Bluetooth, modo escuro, telas, brilho e som"></td>
</tr>
<tr>
<td>Nome e menus do programa ativo, relógio, rede, bateria, programas em segundo plano e botão da área de trabalho.</td>
<td>Wi-Fi, Bluetooth, modo escuro, telas, brilho e som. Abre pelo ícone de rede ou da bateria.</td>
</tr>
</table>

### Papel de parede animado

Use um vídeo em loop ou uma página HTML interativa. Ele pausa quando uma janela cobre a tela e, se você quiser, também na bateria.

O pacote traz quatro opções na pasta `wallpapers`: **Katana Ink** (o dos prints) e **3D Swords**, em HTML; **Arknights Endfield: Foundation of the Void** e **Hakurei Reimu Ripples**, em vídeo. São obras de outros autores, com fontes e créditos em [ORIGEM.txt](recursos/wallpapers/ORIGEM.txt).

![Ajustes do papel de parede](docs/ajustes.webp)

### E também

- **Cursor do Mac** em três tamanhos.
- **Início rápido:** opção de abrir junto com o Windows, antes dos outros programas.

## Atalhos

| Tecla | Ação |
| :--- | :--- |
| Windows | Abre e fecha o Spotlight |
| Win+Tab | Abre e fecha o Mission Control |
| Ctrl+Esc | Menu Iniciar |

Os dois primeiros podem ser trocados nos Ajustes. As outras combinações com a tecla Windows não mudam.

## Dicas

- As configurações ficam em `config.toml`, ao lado do executável.
- Para trocar o ícone de um programa, coloque um PNG em `icones\<nome do exe>.png` ou use o botão direito na dock.
- `mac-dock.exe --sair` encerra pela linha de comando.
- Se um papel de parede HTML não abrir, o motivo fica em `wallpaper.log`, ao lado do executável.

## Limitações

- Programas abertos como administrador ficam com os botões originais, e a tecla Windows volta ao normal enquanto um deles está em uso.
- O Mission Control mostra só a área de trabalho virtual atual.
- O brilho da Central de Controle vale só para a tela do notebook.
- Programas com cursor próprio, como a mira do AutoCAD, não mudam. AutoCAD e Civil 3D também mantêm os botões originais por padrão.

## Compilar

Requisitos: Windows 11 (64 bits) e [Rust](https://rustup.rs) 1.80 ou mais novo, com MSVC ou GNU.

```powershell
powershell -ExecutionPolicy Bypass -File .\scripts\compilar.ps1 -Cursores
```

O script compila, copia o resultado para `dist\` e, com `-Cursores`, baixa os cursores do projeto [apple_cursor](https://github.com/ful1e5/apple_cursor). Depois, abra `dist\mac-dock.exe`. Os papéis de parede ficam em `recursos\wallpapers`.

Se o compilador for o GNU e a pasta tiver acento no nome, a ligação falha. Nesse caso, copie `.cargo\config.exemplo.toml` para `.cargo\config.toml` e aponte `target-dir` para um caminho sem acentos.

Testes: `cargo test`. Um deles consulta o índice de busca e o menu Iniciar do próprio PC.

<details>
<summary>Organização do código</summary>

| Arquivo | Conteúdo |
| :--- | :--- |
| `src/main.rs`, `src/startup.rs` | Início, laço principal, encerramento e abertura com o Windows |
| `src/config.rs`, `src/settings.rs` | Configurações e a tela de Ajustes |
| `src/gfx.rs`, `src/util.rs` | Desenho (Direct2D e Windows.UI.Composition) e utilitários |
| `src/apps.rs` | Janelas, programas e ícones |
| `src/dock.rs`, `src/taskbar.rs` | Dock e barra de tarefas |
| `src/bar.rs`, `src/status.rs`, `src/menus.rs` | Barra superior, dados do sistema e menus |
| `src/tray.rs`, `src/overflow.rs` | Programas em segundo plano |
| `src/control.rs` | Central de Controle |
| `src/buttons.rs`, `src/genie.rs` | Botões das janelas e efeito gênio |
| `src/spotlight.rs`, `src/search.rs` | Spotlight e busca |
| `src/mission.rs` | Mission Control |
| `src/keys.rs` | Tecla Windows e Win+Tab |
| `src/cursor.rs` | Cursor |
| `src/wallpaper.rs`, `src/web.rs` | Papel de parede animado, por vídeo e por HTML |

</details>

## Licença

[MIT](LICENSE). Os cursores e os papéis de parede não são deste projeto: os cursores usam a GPL-3.0, e cada papel de parede segue os termos do seu autor. Este projeto não tem ligação com a Apple nem com a Microsoft; macOS, Dock, Spotlight e Mission Control são marcas da Apple.
