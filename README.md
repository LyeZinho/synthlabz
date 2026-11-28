# SynthLabz

Workstation de síntese modular baseada em nodes, em Rust: motor de áudio lock-free, UI em
[iced](https://iced.rs) (wgpu), áudio via `cpal` e MIDI com hot-plug via `midir`.

```
cargo run -p synthlabz-app            # app (debug: aborta se o callback de áudio alocar)
cargo run -p synthlabz-app --release  # app otimizada
cargo test --workspace                # 104 testes (motor, I/O, UI headless)
```

## Arquitetura

```
crates/
  synthlabz-engine   grafo, compilador, DSP, runtime RT, sessão (sem I/O, 100% testável)
  synthlabz-io       saída de áudio (cpal) e entrada MIDI com hot-plug (midir)
  synthlabz-app      UI iced: canvas, biblioteca, inspector, mixer, teclado, transporte
```

### Threads

| Thread | Papel | Regras |
|---|---|---|
| Áudio (callback cpal) | `AudioEngine::process` | zero alocações, zero locks, zero syscalls (exceto o relógio monotónico) |
| MIDI / controlo | lê portas `midir`, faz scan de hot-plug a cada 750 ms, carimba eventos | único produtor do ring MIDI |
| UI (iced) | edita o `Graph`, compila planos, lê telemetria a cada frame | todas as alocações acontecem aqui |

Comunicação exclusivamente por rings SPSC (`rtrb`):

- **comandos** UI → áudio: `InsertNode`, `RemoveNode`, `SetParam`, `SwapPlan`, transporte, mixer;
- **lixo** áudio → UI: planos e processadores retirados voltam para serem libertados na UI.
  O áudio só retira um comando se houver espaço no ring de lixo, por isso nunca corre um destrutor;
- **eventos** QWERTY e MIDI → áudio (dois rings, fundidos e ordenados no callback);
- **telemetria** áudio → UI: atómicos relaxados (VU, CPU, xruns, playhead) + ring do osciloscópio.

> Porquê um ring em vez de `arc-swap` para o plano: com `ArcSwap` a thread de áudio pode ficar com a
> última referência a um plano antigo e executar o seu `Drop` dentro do callback.

### Do grafo ao plano

1. O `Graph` (serializável) é editado na UI; cada edição estrutural é aplicada a uma cópia e
   *commitada* pela `Session`, que faz diff: nodes inalterados mantêm o processador (fases, delays…),
   parâmetros alterados viram `SetParam`.
2. O compilador encontra ciclos (DFS determinística) e marca as arestas de retorno como **feedback com
   atraso de 1 bloco** — FM e loops de feedback funcionam sem travar a ordenação.
3. Ordenação topológica (Kahn), atribuição de buffers (uma saída = um buffer, constantes para entradas
   desligadas, buffers de mistura para fan-in) → `Plan` linear.
4. `Plan::validate` verifica as invariantes de aliasing de que depende o código `unsafe` do runtime;
   um teste de propriedade gera 200 grafos aleatórios (com ciclos e modulação) e valida todos.

A ordem dos comandos garante que o áudio nunca executa um plano que referencie um slot vazio ou
com um processador de tipo diferente (e o runtime ainda confirma o número de portas antes de chamar).

### "Modulate anything"

Qualquer parâmetro aceita um cabo: largar um cabo num knob liga-o ao parâmetro. O motor calcula o
valor por amostra = valor do knob (suavizado 5 ms) + CV bipolar no espaço normalizado do parâmetro
(curvas exponenciais modulam em oitavas).

### Eventos sample-accurate

Cada evento é carimbado com o relógio do motor quando chega. O callback coloca-o no bloco com uma
latência constante de um buffer, preservando o tempo relativo entre eventos (sem jitter). Os testes
verificam que uma nota enviada para a amostra 100 abre o gate exatamente na amostra 100.

## UI

- **Topo**: páginas (Patch; Sequencer/Perform/Samples no roadmap), stop/play/rec/metrónomo, posição
  BAR.BEAT.16, BPM, osciloscópio, VU master, carga DSP + pico + xruns, undo/redo, ficheiros, pânico,
  seletor de dispositivo e LED MIDI.
- **Biblioteca**: pesquisa, favoritos, categorias, sub-patches prontos; arrastar para o canvas.
- **Canvas**: pan/zoom infinitos, cabos Bézier coloridos por tipo (Áudio laranja, CV azul, Gate verde,
  MIDI magenta, feedback a tracejado), knobs no próprio node, mini-visualizadores (forma de onda,
  ADSR, resposta do filtro, VU do output, passos do sequenciador), seleção em caixa, tooltips.
- **Inspector**: parâmetros com sliders, renomear, ligações; visão geral e atalhos sem seleção.
- **Mixer**: 8 canais alimentados por nodes Output + master; fader, VU, pan, M/S, *quick insert* de
  efeitos (reencaminha o grafo antes do Output do canal).
- **Teclado**: modo Desktop (duas oitavas no QWERTY estilo FL Studio, ←/→ oitava, ↓/↑ velocity,
  velocity dinâmica pelo rato) e modo MIDI (notas recebidas, pitch bend, mod wheel, portas ligadas).
- Todos os painéis são *dockable* (`pane_grid`): arrastar pelo título, redimensionar, maximizar.

Atalhos: `Espaço` play · `Del` apagar · `Ctrl+D` duplicar · `Ctrl+Z`/`Ctrl+Shift+Z` · `Ctrl+S`/`Ctrl+O`
· `F` enquadrar · botão direito/meio ou `Alt` + arrastar para mover o canvas · roda para zoom.

Projetos são ficheiros `.slz` (RON) com o patch, mixer, BPM e câmara.

## Robustez

- Dispositivo de áudio desligado → a app deteta o erro do stream, recria o motor no dispositivo por
  omissão e reencaminha o patch inteiro (`Session::rebind`), mantendo mixer e transporte.
- Sem dispositivo → *null driver* em tempo real para a UI continuar funcional.
- Controlador MIDI desligado/religado → reconectado automaticamente sem tocar no motor.
- Saída master com limitador suave (nunca passa ±1) e proteção contra NaN.

## Roadmap

- [x] Fase 1 — motor lock-free, compilador com feedback, 19 nodes, áudio/MIDI, UI completa do Patch
- [ ] Fase 2
  - [x] Poly-Container (1–16 vozes, roubo de vozes, vozes adormecem), sub-patches, Ctrl+G agrupar,
        biblioteca do utilizador, layout e favoritos persistidos
  - [x] MIDI Learn — botão direito num knob (ou no slider do inspector) e mover um controlo;
        CC / pitch bend / pressure → qualquer parâmetro, também dentro de containers. Aplicado
        na thread de áudio (precisão de bloco, funciona com a janela minimizada); guardado no `.slz`
  - [x] Macros com nome — dentro do container, cada parâmetro escolhe a macro (1–4) que o controla;
        cada macro tem nome e um intervalo de/até por alvo (pode ser invertido). Aplicadas na thread
        de áudio, por isso seguem cabos CV/LFO, MIDI Learn e (no futuro) automação
  - [x] Janelas destacáveis — botão ↗ na barra de cada painel (exceto o canvas) abre-o numa janela
        própria (multi-monitor); fechar a janela ou "Acoplar ↙" devolve-o à grelha. As janelas
        destacadas reabrem no arranque
- [ ] Fase 3 — Sequencer / Piano Roll, gravação de automação (plano: `docs/plans/sequencer.md`)
- [ ] Fase 4 — Performance view, editor de samples/wavetables, SIMD nos nodes mais pesados
