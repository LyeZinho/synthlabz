# SynthLabz — Plano técnico: página Sequencer / Piano Roll (Fase 3)

> Base: branch `feature/midi-learn` (commit `8291688`). Todas as referências `path:linha` são
> relativas a `crates/` e foram lidas com `git show feature/midi-learn:<path>`.
> Roadmap atual: `README.md:107` — "Fase 3 — Sequencer / Piano Roll, gravação de automação".

---

## 0. Ponto de partida (o que o código já dá)

| Peça | Onde | Relevância para o sequencer |
|---|---|---|
| Comandos UI→áudio | `synthlabz-engine/src/engine.rs:120-154` (`Command`) | Acrescentar `SetSong`, `SetLoop`, `SetRecord`, `TouchParam` |
| Garbage ring | `engine.rs:157-161` (`Garbage`), `engine.rs:467-474` (`retire`), `engine.rs:476-481` (só retira um comando se houver slot livre no garbage) | Acrescentar `Garbage::Song` |
| Relógio | `engine.rs:163-173` (`EngineClock::now_ns`) | Timestamps de gravação |
| Recolha de eventos | `engine.rs:562-592` (`collect_events`: peek/`schedule_offset`/insertion sort) | A gravação lê aqui o offset de cada evento ao vivo |
| Loop de render por chunks | `engine.rs:404-430` (chunks de `MAX_BLOCK`=512, `lib.rs:36`) | Os eventos do sequencer são gerados por chunk; o loop parte chunks |
| Transporte | `engine.rs:315-318`, `519-536` (`SetPlaying`/`SetBpm`/`Locate`), `594-600` (`TransportInfo`), `684-687` (avanço de `beat`) | O cursor do sequencer segue `self.beat` |
| Stop = pânico | `engine.rs:519-522` (`playing && !p` → `panic = true`), `564-567` (`AllNotesOff` no offset 0) | Note-offs pendentes |
| MIDI Learn RT | `engine.rs:447-465` (`apply_bindings`), `midimap.rs:58-63` (`ParamRef`), `80-86` (`resolve`), `90-117` (`RtBinding`, `compile`) | A automação usa o mesmo alvo resolvido |
| Entrega de MIDI aos nodes | `plan.rs:28-38` (`Step::Node { midi: bool }`), `compiler.rs:219-226`, `engine.rs:824-825` (`events: if midi { events } else { &[] }`) | **Hoje todos os consumidores recebem o MESMO fluxo global** → precisa de encaminhamento por track |
| Container | `nodes/container.rs:55` (porta `midi`), `330-363` (`distribute` ignora o canal) | Encaminhar por canal MIDI não funciona sem alterar o container |
| MIDI→CV | `nodes/midi.rs:83-84` (filtro de canal só aqui) | — |
| Nodes só-raiz | `nodes/mod.rs:22-26` (`allowed`: `midi.in` só na raiz), `28-52` (`REGISTRY`) | O novo `seq.track` também é só-raiz |
| Session | `session.rs:84-98` (campos), `90-91` (`undo/redo: Vec<Graph>`), `171-174` (`sync_bindings`), `307-387` (`commit`), `382-384` (recompila bindings após cada commit), `391-407` (`edit`), `505-511` (`checkpoint`), `574-600` (undo/redo/load), `604-619` (transporte) | O `Song` vive aqui, com undo unificado |
| Telemetria | `telemetry.rs:55-78` (atómicos relaxed, "torn set harmless for display") | Playhead lido de `beat`; não serve para mapear tempo→beat com rigor |
| MIDI externo | `synthlabz-io/src/midi.rs:169` (timestamp no callback midir), `143-144` (`send_at` + `MidiNotice::Message`), `29` (a notice **não** traz `time_ns`) | A gravação deve ser feita a partir do motor, não das notices |
| App | `synthlabz-app/src/app.rs:41-59` (`Page`), `82-141` (`Message`), `161` (`recording`), `436-441` (`ToggleRecord` placeholder), `461-467` (`SelectPage` → toast), `679-729` (`on_frame`), `788-792` (`BeginParam`/`Param`), `811-856` (`on_key`) | Página, mensagens e atalhos |
| Projeto | `app/src/project.rs:9` (`FORMAT_VERSION = 1`), `18-29` (`Project`), `40-46` (`from_ron` rejeita versões futuras) | Formato v2 |
| Layout | `app/src/config.rs:13-15` (`LayoutNode`), `58-63` (`is_valid` exige `Canvas`), `68-90` (`default_layout`), `app/src/view.rs:9-33` (`pane_body`), `75-108` (`view`) | Um `pane_grid::State` por página |
| Câmara | `app/src/layout.rs:209-245` (`Camera` com zoom uniforme) | O piano roll precisa de zoom X/Y independente |
| Canvas | `app/src/canvas.rs:70-82` (`NodeCanvas`), `85-110` (`Drag`), `113-120` (`CanvasState`), `155-158` (`Program`) | Padrão a replicar |
| QWERTY | `app/src/keyboard.rs:37-74` (quase todas as letras e dígitos são notas), `128-131` (setas = oitava/velocity) | Conflitos de atalhos |
| Testes | `engine/tests/realtime.rs:6` (`#![cfg(debug_assertions)]`), `63-67` (`assert_no_alloc(|| engine.process_at(..))`); `app/src/app.rs:982-993` (snapshot `iced_test::Simulator`); `canvas.rs:942-1119` (eventos simulados no canvas) | Padrões de teste |

**Duas constatações que moldam o desenho:**

1. **Não há encaminhamento de MIDI por destino.** `run_plan` dá o mesmo `&[TimedEvent]` a todos os
   nodes com `midi == true` (`engine.rs:824-825`). E o Poly Container distribui notas sem olhar ao canal
   (`container.rs:334-343`). Usar o canal MIDI para separar tracks obrigaria a mexer no container
   e colidiria com os canais dos controladores externos. Por isso proponho um **node fonte `seq.track`**
   e uma **máscara de rotas** no plano (secção 2.3).
2. **A telemetria não dá um par (ns, beat) coerente.** Os campos são independentes
   (`telemetry.rs:55-56`) e não há timestamp do início do bloco. Converter `time_ns → beat` na UI
   ficaria sujeito a jitter e a leituras inconsistentes. A conversão exata acontece no motor, que já
   calcula o offset de cada evento (`engine.rs:570`). Por isso proponho um **capture ring** do motor
   para a UI (secção 3).

---

## 1. Modelo de dados

### 1.1 Princípios
- **Tempo em ticks inteiros** (`PPQ = 960` por semínima). A quantização fica exata, o serde é estável
  e não há deriva de `f64` em edições repetidas. O snapshot RT converte para `f64` beats.
- **Padrões reutilizáveis + arranjo linear** (modelo FL/Bitwig): um `Pattern` guarda notas; um `Clip`
  coloca uma instância de um padrão numa track, com início, duração e offset. Editar o padrão altera
  todas as instâncias. "Tornar único" duplica o padrão.
- **Automação ao nível da track, em tempo absoluto de canção.** O alvo é `midimap::ParamRef`
  (`midimap.rs:58-63`), com `kind` para proteger contra ids reciclados.
- **Valores de automação normalizados 0..1.** São convertidos com `ParamDesc::from_norm`, como no
  MIDI Learn (`engine.rs:456`), o que preserva as curvas log/stepped.
- O modelo vive no **engine crate** (`synthlabz-engine/src/song.rs`), porque a `Session` precisa dele
  para o undo e para compilar. O crate continua sem depender de iced.

### 1.2 Structs propostas (`synthlabz-engine/src/song.rs`)

```rust
use crate::midimap::ParamRef;
use serde::{Deserialize, Serialize};

/// Ticks por semínima.
pub const PPQ: u32 = 960;
pub const MAX_TRACKS: usize = 16;
pub const MAX_LANES: usize = 64;
pub type Tick = u64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TrackId(pub u32);
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PatternId(pub u32);

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Song {
    #[serde(default)]
    pub tracks: Vec<Track>,
    #[serde(default)]
    pub patterns: Vec<Pattern>,
    #[serde(default)]
    pub loop_region: Option<LoopRegion>,
    #[serde(default = "TimeSig::four_four")]
    pub time_sig: TimeSig,
    /// Grelha de edição e de quantização por omissão.
    #[serde(default)]
    pub grid: Grid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeSig { pub num: u8, pub den: u8 }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoopRegion { pub start: Tick, pub end: Tick, pub enabled: bool }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Track {
    pub id: TrackId,
    /// Rota RT 0..MAX_TRACKS. É estável e é o valor do parâmetro "track" do node `seq.track`.
    pub slot: u8,
    pub name: String,
    pub color: [u8; 3],
    #[serde(default)] pub mute: bool,
    #[serde(default)] pub solo: bool,
    #[serde(default)] pub armed: bool,
    #[serde(default)] pub clips: Vec<Clip>,
    #[serde(default)] pub automation: Vec<AutomationLane>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Clip {
    pub pattern: PatternId,
    /// Posição na canção.
    pub start: Tick,
    /// Duração na canção. Se for maior que o padrão, o padrão repete em loop.
    pub length: Tick,
    /// Início dentro do padrão (corte à esquerda).
    #[serde(default)] pub offset: Tick,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pattern {
    pub id: PatternId,
    pub name: String,
    pub length: Tick,
    #[serde(default)] pub notes: Vec<Note>,
    /// 0.0 = direito, 1.0 = máximo (a colcheia/semicolcheia par atrasa até 2/3 do passo).
    #[serde(default)] pub swing: f32,
    #[serde(default)] pub swing_grid: Grid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    pub start: Tick,
    pub length: Tick,
    pub key: u8,
    /// 1..=127 (compatível com MIDI; o motor normaliza para 0..1 como em `event.rs:54`).
    pub velocity: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Grid { Bar, Half, Quarter, Eighth, #[default] Sixteenth, ThirtySecond, Triplet8, Triplet16 }

impl Grid {
    /// Tabela de ticks (sem cadeias de if/else).
    pub const fn ticks(self) -> Tick {
        const T: [Tick; 8] = [4 * 960, 2 * 960, 960, 480, 240, 120, 320, 160];
        T[self as usize]
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutomationLane {
    pub target: ParamRef,
    #[serde(default = "yes")] pub enabled: bool,
    pub points: Vec<AutoPoint>, // ordenados por tick
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AutoPoint { pub tick: Tick, pub value: f32, #[serde(default)] pub curve: Curve }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Curve { #[default] Linear, Hold, Smooth }
```

Invariantes, garantidas por `Song::sanitize()` (análogo a `Graph::sanitize`, `graph.rs:238`):
`length > 0`; notas ordenadas por `(start, key)`; `key <= 127`; `velocity` entre 1 e 127; pontos de
automação ordenados e com valores entre 0 e 1; `slot` único e menor que `MAX_TRACKS`; clips de cada
track sem sobreposição (ou com sobreposição permitida e "o último ganha", a decidir na UI).

### 1.3 Operações puras de edição (`song.rs`, testáveis sem UI)
Um `enum SongEdit` com despacho por `match`, uma função por variante:
`AddTrack`, `RemoveTrack`, `AddClip`, `MoveClip`, `ResizeClip`, `SplitClip`, `AddNotes`, `RemoveNotes`,
`MoveNotes{dt, dkey}`, `ResizeNotes{dlen}`, `SetVelocity`, `Quantize{grid, strength, ends}`,
`SetSwing`, `SetLoop`, `AddPoint`, `MovePoint`, `RemovePoints`, `ReplaceRange{track, pattern, from, to, notes}`.
Os `NoteRef { pattern, index }` são estáveis dentro de uma edição. A seleção é guardada na UI por
`(start, key)` para sobreviver ao reordenamento.

### 1.4 Quantização e swing
- **Quantizar é destrutivo e anulável.** `q(t) = t + strength · (round(t/g)·g − t)`, com opção para
  quantizar também o fim. Na gravação há "quantizar ao gravar" opcional (questão 4).
- **Swing é não destrutivo.** É aplicado **na compilação do snapshot** (UI thread): a cada par de
  passos de `swing_grid`, o passo ímpar atrasa `swing · g/3`. A duração encurta na mesma medida para
  não sobrepor. O motor nunca vê swing, o que mantém o RT simples.

### 1.5 Evolução do `.slz`
- `project.rs:9`: `FORMAT_VERSION = 2`.
- `project.rs:18-29`: novo campo
  `#[serde(default, skip_serializing_if = "Song::is_empty")] pub song: Song`.
- Ficheiros v1 abrem sem alterações (`serde(default)`). Ficheiros v2 abertos por uma build antiga são
  rejeitados por `from_ron` (`project.rs:42-44`). É o comportamento desejado: não se perde a canção em
  silêncio.
- `App::project()` (`app.rs:361-365`) passa a preencher `p.song = self.session.song().clone()`. O
  `ProjectOpened` chama `session.load_song(..)` depois de `session.load(graph)`.
- Teste de fixture: um `.slz` v1 literal (string RON no teste) tem de continuar a abrir.

---

## 2. Execução no motor

### 2.1 Onde corre
O sequencer corre **na audio thread**, a partir de um **snapshot imutável** (`SongSnapshot`) compilado
na UI thread e trocado por `Command::SetSong(Box<SongSnapshot>)`. O snapshot antigo volta por
`Garbage::Song`. É exatamente o padrão de `SwapPlan` e `SetBindings` (`engine.rs:509-518`).
Vantagens: a reprodução fica sample-accurate e continua com a UI minimizada ou bloqueada, tal como o
MIDI Learn (`midimap.rs:4-8`).

### 2.2 Snapshot compilado (`synthlabz-engine/src/sequencer.rs`)

```rust
pub struct SongSnapshot {
    pub(crate) version: u64,
    /// Notas achatadas por track, em beats absolutos, ordenadas por início.
    /// Já incluem repetições de clips, offsets, swing e mute/solo.
    pub(crate) tracks: [TrackNotes; MAX_TRACKS],
    pub(crate) lanes: Box<[RtLane]>,          // <= MAX_LANES
    pub(crate) end_beat: f64,                 // fim da canção (para "parar no fim", opcional)
}
pub(crate) struct TrackNotes { pub on: Box<[RtNote]> }          // ordenado por start
#[derive(Clone, Copy)] pub(crate) struct RtNote { start: f64, end: f64, key: u8, vel: f32 }
pub(crate) struct RtLane { target: RtTarget, points: Box<[(f64, f32, Curve)]> }
```

- `compile_song(song: &Song, graph: &Graph, version) -> SongSnapshot` é uma função pura, usada na
  UI thread.
- **Refatoração partilhada com o MIDI Learn:** extrair de `midimap::compile` (`midimap.rs:103-117`)
  um `RtTarget { slot, inner, param, desc }` e `fn resolve_rt(graph, &ParamRef) -> Option<RtTarget>`.
  `RtBinding` passa a ser `{ source, target: RtTarget }`. Também se extrai
  `fn apply_target(nodes, &RtTarget, value)` do corpo de `apply_bindings` (`engine.rs:456-462`), e
  bindings e automação usam o mesmo caminho.
- A **Session recompila e envia o snapshot** em `commit` (ao lado de `sync_bindings`,
  `session.rs:382-384`), porque mudar o grafo altera slots e alvos. Também o faz em qualquer edição do
  Song.

### 2.3 Encaminhamento de notas por track: node `seq.track` + máscara de rotas
- **Node novo** `seq.track` ("Track In") em `nodes/seq.rs`: sem entradas, uma saída
  `SignalType::Midi`, parâmetro `ParamDesc::stepped("track", 1.0, 16.0, 1.0)`. O processor está vazio,
  como o `MidiIn` (`nodes/midi.rs:18-22`). É **só-raiz** (`nodes/mod.rs:24`: acrescentar a
  `root_only`), porque os containers não se aninham e o container já tem porta `midi`
  (`container.rs:55`).
- **Plano:** `Step::Node { midi: bool }` (`plan.rs:36-37`) passa a ser `midi: MidiRoutes`
  (`struct MidiRoutes(u32)`: bit 0 = ao vivo/`midi.in`, bit `1+n` = track `n`). `compiler.rs:219-226`
  calcula a máscara a partir dos **nodes de origem** dos cabos MIDI que chegam à porta: `midi.in` dá
  `LIVE` e `seq.track` com parâmetro p dá `track(p-1)`. A Voice In mantém o comportamento atual
  (recebe sempre os eventos por voz, `compiler.rs:219-220`).
- **Engine:** substituir `chunk_events: Vec<TimedEvent>` (`engine.rs:311`) por
  `routes: [Vec<TimedEvent>; 1 + MAX_TRACKS]` (cada um com `with_capacity(MAX_EVENTS)` em `create`,
  `engine.rs:362-363`) e um `merge: Vec<TimedEvent>` de rascunho. Em `run_plan` (`engine.rs:824-825`):
  - máscara 0 → `&[]`;
  - um único bit → `&routes[i]` (zero cópias; é o caso comum);
  - vários bits → merge de listas já ordenadas para `merge` (com limite de capacidade), depois esse
    slice.
  `run_plan` recebe `&[Vec<TimedEvent>]` em vez de `&[TimedEvent]`.
- **Mudar o parâmetro "track" de um `seq.track` muda o encaminhamento.** Deve recompilar o plano, como
  já acontece com o canal do Output (`session.rs:529-540`). Por isso `set_param` passa a usar uma
  tabela de "parâmetros que reestruturam" (`kind, param) → Restructure::{Plan, Instance}` em vez dos
  dois `bool` atuais, e o `midimap::learnable` (`midimap.rs:74-77`) consulta a mesma tabela.
- **Monitorização:** com uma track armada, os eventos ao vivo são **também** copiados para
  `routes[1+slot]`, para o instrumento dessa track soar quando se toca. Um node ligado a `midi.in` e a
  `seq.track` da mesma track receberia as notas duplicadas; o compilador avisa (diagnóstico no
  canvas).
- **UX:** ao criar uma track na página Sequencer, a ação "Novo instrumento" faz numa única edição
  anulável: insere `seq.track`, define o slot e liga-o à porta `midi` do container escolhido (ou cria
  um Poly Synth a partir de `presets`).

**Alternativa rejeitada:** usar o canal MIDI. Exigiria filtro de canal em `Container::distribute`
(`container.rs:330-363`) e partilharia canais com hardware externo. Ver questão 1.

### 2.4 Cursor de reprodução (estado na audio thread)

```rust
pub(crate) struct SeqRuntime {
    song: Option<Box<SongSnapshot>>,
    next: [usize; MAX_TRACKS],          // índice da próxima nota (partition_point)
    sounding: [u128; MAX_TRACKS],       // bitset de teclas a soar
    ends: [[f64; 128]; MAX_TRACKS],     // fim de cada tecla a soar
    lane_last: [f32; MAX_LANES],        // último valor aplicado (só envia quando muda)
    touched: [bool; MAX_LANES],         // override por gesto (secção 3.3)
    loop_: Option<(f64, f64)>,
    recording: Option<RecordArm>,
}
```

Tudo tem tamanho fixo. Não há `Vec` crescente, `HashMap` nem `Box` novo no callback.

**Geração por chunk** (nova função `SeqRuntime::render(b0, bpf, frames, routes)`, chamada dentro do
ciclo de `engine.rs:406-416` antes de `render_chunk`):
1. A janela em beats é `[b0, b1)`, com `b1 = b0 + bpf·frames`.
2. **Note-offs:** para cada bit em `sounding[t]` com `ends <= b1`, emitir `NoteOff` no offset
   `((end−b0)/bpf)` e limpar o bit.
3. **Note-ons:** enquanto `on[next].start < b1`, emitir `NoteOn`. Se a tecla já soa, primeiro um
   `NoteOff` no mesmo offset (retrigger). Depois marcar `sounding` e `ends`.
4. Juntar aos eventos ao vivo do chunk em `routes[0]` (já separados pelo código atual,
   `engine.rs:409-415`) e fazer insertion sort por offset em cada rota tocada (mesmo algoritmo de
   `engine.rs:585-591`).
5. Respeitar a capacidade com `len < capacity`; os excedentes contam em `telemetry.dropped_events`.

### 2.5 Loop, locate, stop, BPM
- **Loop:** `Command::SetLoop(Option<(f64, f64)>)`. No ciclo de chunks, `frames` passa a ser
  `min(total−pos, MAX_BLOCK, frames_até(loop_end))`. Ao atingir `loop_end` dentro do bloco, o chunk é
  partido, `self.beat = loop_start` e o cursor faz re-seek. Assim cada chunk tem um `TransportInfo`
  linear (`processor.rs:7-14`), e o `Clock` (`seq.rs:23-36`) e o metrónomo (`engine.rs:690-714`)
  continuam corretos sem saber do loop. No salto, emite-se `NoteOff` das notas que soam e cujo `end`
  ultrapassa `loop_end` (corte limpo).
- **Locate** (`engine.rs:531-535`): para além do que já faz, emite `NoteOff` de tudo o que está em
  `sounding` (para a rota da track, não `AllNotesOff` global) e faz re-seek com `partition_point`
  (pesquisa binária, sem alocação). As notas que começaram antes do novo beat e ainda soariam **não**
  são reiniciadas (comportamento DAW por omissão; "chase notes" fica para depois).
- **Stop** (`engine.rs:519-526`): mantém o pânico atual (que também corta notas ao vivo) e limpa
  `sounding`. O `AllNotesOff` de `collect_events` (`engine.rs:564-567`) passa a ser escrito em **todas**
  as rotas.
- **Troca de snapshot** (`SetSong`): faz re-seek no beat atual. As notas que já soam mantêm o `end`
  antigo e terminam naturalmente, sem cliques nem notas presas.
- **BPM:** o snapshot está em beats e o cursor avança com `beats_per_frame` recalculado em cada chunk
  (`engine.rs:599`), por isso `SetBpm` tem efeito no chunk seguinte sem recompilar. A automação de
  tempo fica fora de âmbito.
- **Mute/solo de track:** tratados na compilação. É barato, porque o snapshot só tem as tracks
  audíveis. As notas a soar de uma track silenciada recebem `NoteOff` no re-seek.

### 2.6 Automação no motor
- É aplicada por chunk (no máximo 512 frames, ≈10,7 ms a 48 kHz), avaliando cada `RtLane` no beat a
  meio do chunk. O `ParamState` já suaviza ~5 ms (ver skill: "Smoothed params"), por isso não há
  "zipper".
- Só é enviada quando `|v − lane_last| > ε`, através de `apply_target`. É o mesmo caminho de
  `apply_bindings` (`engine.rs:457-462`) e funciona também em parâmetros internos de containers via
  `set_inner_param`.
- **Precedência:** a automação aplica-se depois de `apply_bindings`. Enquanto `touched[l]` estiver
  ativo (gesto de knob ou controlo MIDI-learned em gravação), a lane é ignorada. Isto dá o "touch mode"
  clássico.
- **Na UI:** os knobs mostram o valor automatizado sem mutar o grafo. A App calcula em `on_frame` um
  `automation_overlay: Vec<(ParamRef, f32)>` a partir do playhead e passa-o ao `NodeCanvas`, como os
  campos `learned`/`learning` (`canvas.rs:79-81`). Assim não há ruído no undo nem `dirty` a cada frame.

### 2.7 Pontos de integração concretos em `engine.rs`

| Linha(s) | Alteração |
|---|---|
| `120-154` | `Command::{SetSong(Box<SongSnapshot>), SetLoop(Option<(f64,f64)>), SetRecord(Option<RecordArm>), TouchLane{lane:u16, on:bool}}` |
| `157-161` | `Garbage::Song(Box<SongSnapshot>)` |
| `298-327` | campos `seq: SeqRuntime`, `routes`, `merge`, `capture: Producer<Captured>` |
| `330-380` | `create`: anéis e buffers pré-alocados; `EngineHandle` ganha `capture: Consumer<Captured>` |
| `399-402` | após `collect_events`: `capture_live_events()` (secção 3) |
| `404-416` | ciclo de chunks: limite ao `loop_end`, `seq.render(..)`, wrap |
| `476-559` | `drain_commands`: braços novos (cada braço é um método curto; o `match` despacha) |
| `519-535` | stop/locate: `seq.release_all(routes)` + re-seek |
| `562-592` | `AllNotesOff` em todas as rotas |
| `604-605`, `757-831` | `run_plan(plan, nodes, &routes, ..)` + seleção do slice por `MidiRoutes` |
| `telemetry.rs:55-78` | `recording: AtomicBool`, `song_version: AtomicU64`, `loop_start/loop_end: AtomicF64` (para a UI) |

---

## 3. Gravação

### 3.1 Notas (QWERTY e MIDI externo): capture ring no motor
- O QWERTY (`app.rs:418-423` → `EventSender::send`, `engine.rs:183-186`) e o MIDI externo
  (`io/midi.rs:169` → `send_at`) **já chegam ao motor com `time_ns` do `EngineClock`**.
- Em `collect_events`, com `recording.is_some() && playing`, para cada evento ao vivo com offset
  `o`, calcula-se `beat = self.beat + o·bpf − comp` (wrap no loop) e faz-se push de
  `Captured { beat: f64, event: MidiEvent }` num **novo ring rtrb** (capacidade 4096). Não aloca. Se o
  ring estiver cheio, conta em telemetria.
- `comp` é a compensação de latência em beats. Por omissão é a latência de agendamento
  (`latency_ns` = um buffer, `engine.rs:400-401`), para a nota cair onde o músico a ouviu e não um
  buffer depois. Pode acrescentar-se um offset configurável para a latência de saída do dispositivo
  (questão 4).
- **Porque não fazer isto na UI com a telemetria:** `MidiNotice::Message` não traz `time_ns`
  (`io/midi.rs:29,144`). Mesmo que trouxesse, `beat` e `frames` são atómicos independentes, sem
  timestamp de bloco (`telemetry.rs:55-77`). O motor é o único sítio com a correspondência exata
  ns→offset→beat.
- **Montagem do take (UI thread)**, novo módulo `synthlabz-engine/src/record.rs` (puro, testável):
  `TakeBuilder` emparelha NoteOn/NoteOff por tecla e converte beats em ticks. Notas ainda abertas
  aparecem "fantasma" no piano roll a crescer com o playhead. O `on_frame` (`app.rs:679-729`) faz
  `drain_capture()`.
- **Commit do take**, numa única entrada de undo: no stop, ao desarmar e em cada volta do loop
  (estilo "loop recording": cada volta é anulável à parte).
  - **Overdub:** `AddNotes` no padrão do clip sob o playhead. Se não houver clip, cria um clip e um
    padrão novo, arredondados ao compasso.
  - **Substituir:** `ReplaceRange { from: punch_in, to: punch_out }` apaga as notas do intervalo
    gravado e insere as novas.
  - O modo é um `enum RecordMode { Overdub, Replace }` no transporte. Os botões vêm de uma tabela
    `(modo, rótulo, ícone)`.
- **Contagem prévia** (opcional): `Locate(beat − 1 compasso)` com metrónomo forçado. A captura só
  começa a partir do beat de punch-in.

### 3.2 Automação a partir de controlos MIDI-learned
- O capture ring também recebe CC, bend e pressure quando há gravação.
- A UI mapeia `MidiSource → ParamRef` através de `session.midi_bindings()` (o mesmo filtro de
  `mirror_midi`, `session.rs:159-168`) e acrescenta pontos à lane da track armada (ou da primeira track
  se nenhuma estiver armada; questão 3). Os pontos são simplificados com Ramer-Douglas-Peucker
  (tolerância 0,5 %) no commit.
- O `Command::TouchLane{on:true}` é enviado ao primeiro evento do controlo; `on:false` é enviado
  300 ms após o último. Durante o toque a lane não sobrepõe o gesto.

### 3.3 Automação a partir de gestos de knob (UI)
- Já existem os pontos de gesto: `CanvasMsg::BeginParam`/`Param` (`app.rs:788-792`) e
  `InspectorParam`/`InspectorGestureEnd` (`app.rs:120-121`).
- Com gravação ativa: `BeginParam` faz `TouchLane{on:true}` e abre a lane. Cada `Param` acrescenta um
  ponto no beat estimado: `telemetry.beat` mais a extrapolação desde o último frame
  (`bpm/60·Δt`). A precisão é de ~1 frame de UI (≈16 ms), suficiente para gestos manuais. O fim do
  gesto faz `TouchLane{on:false}`, RDP e commit. A gravação manual vai para o mesmo `undo`.
- Sem gravação, o gesto altera o valor base (comportamento atual).

---

## 4. UI

### 4.1 Estrutura
- `Page::Sequencer` passa a ser selecionável (`app.rs:461-467`). `App.panes` torna-se
  `pages: PageLayouts { patch: pane_grid::State<PaneKind>, sequencer: pane_grid::State<PaneKind> }`
  e `view.rs:75-108` escolhe o estado pela página. `PaneKind` (`app.rs:21-27`) ganha `Arrange`,
  `PianoRoll` e `Lanes`. O `pane_body` (`view.rs:9-33`) despacha-os. `Mixer`, `Keyboard` e `Inspector`
  são reutilizáveis nas duas páginas.
- `config.rs`: `AppConfig` ganha `#[serde(default)] seq_layout: Option<LayoutNode>`; `is_valid`
  (`config.rs:58-63`) passa a receber o pane obrigatório da página (`Canvas` ou `PianoRoll`).
  O `default_seq_layout()` é Arrange em cima, PianoRoll e Lanes em baixo, com Mixer à direita.
- Novo módulo `synthlabz-app/src/sequencer/`:
  - `mod.rs`: `SeqView` (estado de vista: track e clip selecionados, ferramenta, grelha, seleção de
    notas, `TimeCamera`s) e `SeqMsg`;
  - `geometry.rs`: geometria pura sem iced::canvas, como `layout.rs` (ticks↔px, teclas↔px, hit test
    de notas, bordas, pontos);
  - `arrange.rs`: canvas de tracks e clips;
  - `piano_roll.rs`: canvas do piano roll;
  - `lanes.rs`: velocity lane e lanes de automação;
  - `tools.rs`: tabela de ferramentas e atalhos.
- **Câmara própria.** A `Camera` atual tem zoom uniforme (`layout.rs:209-245`), por isso cria-se
  `TimeCamera { px_per_beat: f32, scroll_beat: f64, px_per_key: f32, scroll_key: f32 }`, com zoom
  horizontal e vertical independentes (Ctrl+roda = X, Shift+roda = Y, roda = scroll). O eixo X é
  partilhado entre Arrange, PianoRoll e Lanes quando "seguir" está ligado.
- **Desempenho do canvas.** Usar `canvas::Cache` para grelha e notas, invalidado só por
  `song_version` ou mudança de câmara. O playhead e as notas fantasma desenham-se numa camada sem cache
  em cada frame. O `NodeCanvas` atual redesenha tudo; aqui isso não escala para milhares de notas.
- **Playhead:** `app.meters.beat` (`app.rs:713`, vindo de `telemetry.beat`), interpolado por
  `Instant` entre frames para movimento suave. "Seguir playhead" faz page-flip quando sai do ecrã.
- **Interações** (enum `Drag` como em `canvas.rs:85-110`; o arranque usa `mouse_area(..).on_press`,
  pitfall da skill):
  - Desenhar (clique numa célula vazia cria uma nota com a duração da última nota usada, arrastar
    define a duração);
  - Selecionar (clique, Shift-clique aditivo, caixa);
  - Mover (arrastar o corpo, com snap à grelha; Alt desliga o snap; Ctrl+arrastar duplica);
  - Redimensionar (arrastar a borda direita ou esquerda, cursor `ResizingHorizontally`);
  - Apagar (botão direito ou ferramenta borracha);
  - Cortar (ferramenta tesoura).
  - Cada gesto faz checkpoint no início e um único commit no fim (como `BeginMove`, `app.rs:762`).
    Durante o arrasto a UI desenha uma pré-visualização local sem tocar no `Song`, e o `Song` só é
    alterado e recompilado no release (evita centenas de snapshots por segundo).
  - Pré-escuta: ao criar ou mover uma nota, envia `NoteOn`/`NoteOff` curto pela rota da track. Usa o
    `EventSender` do teclado com a track armada para monitorização.
- **Velocity lane:** barras por nota, alinhadas pelo X do piano roll. Arrastar uma barra ajusta a
  velocity; arrastar no vazio desenha uma rampa sobre as notas selecionadas.
- **Lanes de automação:** uma lane por `AutomationLane`, com seletor de alvo. "Adicionar lane" lista os
  parâmetros learnable (reutiliza `midimap::learnable`). O botão direito num knob do patch passa a ter
  "Automatizar na track…". As lanes têm pontos, segmentos com curva, desenho a lápis e valores mostrados
  com a unidade do `ParamDesc`.
- **Gravação:** o botão ● do transporte (`transport.rs:66`, hoje "em breve") fica real. Ao lado aparece
  um seletor Overdub/Substituir e um toggle de loop. O botão "Arm" fica no cabeçalho de cada track.

### 4.2 Mockup ASCII (página Sequencer)

```
┌─ SynthLabz — demo.slz • ───────────────────────────────────────────────────────────────────────────┐
│ [Patch] [Sequencer] [Perform] [Samples]   ■ ▶ ● ⟲  Overdub▾  ♩=120  4/4   003.2.1   CPU 12%   ⚙  │
├─ Arranjo ───────────────────────────────────────────────── 1/16 ▾  Snap ✓  [–]──●──[+] ───── ⤢ ─┤
│            │1       │2       │3       │4       │5       │6       │7       │8       │              │
│            │        ⟦════════ loop ════════⟧                                        │              │
│ ● Lead   R │▓▓ Lead A ▓▓▓▓▓│▓▓ Lead A ▓▓▓▓▓│░░ Lead B ░░░░░░░░░░░│                 │  Mixer      │
│ ○ Bass   M │███ Bass ███████████████████████████████████████████████│               │  ┃ ┃ ┃ ┃    │
│ ○ Drums  S │▒ Kit ▒│▒ Kit ▒│▒ Kit ▒│▒ Kit ▒│▒ Kit ▒│▒ Kit ▒│       │               │  ┃ ┃ ┃ ┃    │
│ + Nova track ▾ (Novo instrumento / Ligar a node existente)        ▲ playhead          │  1 2 3 4    │
├─ Piano Roll — Lead A (track Lead) ──────── ✎ Desenhar  ⬚ Selecionar  ⌫ Apagar  ✂ Cortar ─ ⤢ ──┤
│  C5 ▕█│        ┌────┐                     ┌──────────┐                                            │
│  B4 ▕ │        │    │      ┌──┐           │          │                                            │
│  A4 ▕█│ ┌─────┐└────┘      │  │    ┌───┐  └──────────┘                                            │
│  G4 ▕ │ │     │            └──┘    │   │                                                        │
│  F4 ▕█│ └─────┘                    └───┘         ┊ (nota fantasma a gravar)                       │
│  E4 ▕ │                                          ┊                                              │
│  C4 ▕█│·····│·····│·····│·····│·····│·····│·····│·····│                                          │
├─ Velocity ─────────────────────────────────────────────────────────────────────────────────────────┤
│        ▇        ▅      ▆          ▇     ▃                                                       │
├─ Automação: Poly Synth › SVF › cutoff  [▾ alvo] [Latch▾] ─────────────────────────────────────────┤
│        ●──────╮            ╭──────●                                                              │
│               ╰────●───────╯                                                                     │
└───────────────────────────────────────────────────────────────────────────────────────────────────┘
```

### 4.3 Mensagens (orientadas a tabela)
- `Message::Seq(SeqMsg)` com `fn on_seq(&mut self, msg) -> Task<Message>`, que despacha para métodos
  curtos.
- As edições passam por `Session::edit_song(SongEdit)`. Não há lógica de edição na UI.
- `SeqMsg` inclui `Tool(Tool)`, `Grid(Grid)`, `Camera(TimeCamera)`, `Piano(PianoMsg)`,
  `Arrange(ArrangeMsg)`, `Lane(LaneMsg)`, `Arm(TrackId)`, `RecordMode(RecordMode)`, `ToggleLoop`,
  `Quantize`.
- **Ferramentas:** `const TOOLS: &[ToolSpec] = &[ToolSpec { tool: Tool::Draw, label: "Desenhar",
  icon: "✎", key: Shortcut::alt(Code::Digit1) }, …]`. A barra e o `on_key` leem a mesma tabela.

### 4.4 Atalhos
O QWERTY usa quase todas as letras e os dígitos 2,3,5,6,7,9,0 (`keyboard.rs:37-74`) e as setas
(`keyboard.rs:128-131`). Por isso os atalhos do Sequencer usam modificadores. A tabela
`SEQ_SHORTCUTS: &[(Shortcut, SeqMsg)]` é consultada em `on_key` (`app.rs:811-856`) antes do QWERTY,
só quando `page == Sequencer`:

| Atalho | Ação |
|---|---|
| Espaço / Home | Play-pausa / ir para o início (já existem) |
| Ctrl+R | Gravar |
| Ctrl+L | Loop ligado/desligado; Ctrl+Shift+L = loop na seleção |
| Ctrl+Q | Quantizar a seleção (grelha atual) |
| Ctrl+D / Ctrl+A / Delete | Duplicar / selecionar tudo / apagar (reutiliza a semântica de `app.rs:822-836`) |
| Ctrl+Z / Ctrl+Shift+Z | Undo/redo unificados (grafo + canção) |
| Alt+1..4 | Ferramentas Desenhar, Selecionar, Apagar, Cortar |
| Alt+←/→ | Mover a seleção um passo da grelha |
| Alt+↑/↓ (Shift = oitava) | Transpor |
| Ctrl+roda / Shift+roda | Zoom X / Zoom Y |
| Tab | Alternar entre Patch e Sequencer |
| Esc | Limpar a seleção (já existe) |

---

## 5. Estratégia de testes

| Camada | Tipo | Exemplos (escritos antes do código: RED→GREEN→REFACTOR) |
|---|---|---|
| `song.rs` | unitários | round-trip RON; `sanitize`; `Grid::ticks`; cada `SongEdit` (mover, redimensionar, quantizar com força 0/0,5/1, split de clip, `ReplaceRange`); fixture v1 sem `song` abre |
| `sequencer.rs` compile | unitários | clip com loop de padrão expande N repetições; offset corta notas; swing 0 é identidade e swing 1 atrasa ímpares 1/3; mute/solo; alvos de lanes com id reciclado são descartados (como `midimap.rs:168-172`) |
| `SeqRuntime` | unitários | nota a cavalo entre dois chunks: on no chunk 1, off no chunk 2 com offset exato; retrigger da mesma tecla; re-seek após locate; troca de snapshot a meio de uma nota não a prende |
| compiler | unitários | `MidiRoutes` a partir de `midi.in` e `seq.track`; fan-in de duas fontes → dois bits (como `compiler.rs:388-400`) |
| Engine RT | `tests/realtime.rs` com `assert_no_alloc`, gated por `cfg(debug_assertions)` | (a) reprodução de 16 tracks × 1000 notas com blocos de 1..2048 frames, `SetSong` a cada 10 blocos, sem alocações; (b) **sample-accuracy**: nota em beat 1.0 a 120 bpm/48 kHz → gate do `midi.cv` sobe exatamente no frame 24000; (c) loop de 1 compasso: wrap parte o chunk, `Clock` continua a pulsar certo, sem notas presas (`sounding == 0` após stop); (d) BPM muda a meio → próxima nota no frame previsto; (e) automação move o cutoff de um SVF dentro de um container (`set_inner_param`); (f) capture ring: eventos com `time_ns` conhecidos → `Captured.beat` esperado ± 1 frame; ring cheio não aloca; (g) isolamento: track 2 não chega a um container ligado à track 1 |
| Session | unitários | undo/redo intercalado de grafo e canção; `commit` reenvia snapshot quando o grafo muda; apagar um node com lane → lane fica órfã (UI mostra ⚠) mas não é aplicada |
| `TakeBuilder` | unitários | emparelhar on/off; nota aberta no stop fecha no beat de stop; overdub vs replace; wrap de loop cria takes separados |
| `sequencer/geometry.rs` | unitários puros | ticks↔px com zoom; hit test de corpo vs borda (tolerância em px); snap; caixa de seleção |
| Canvas piano roll | `iced_test::Simulator` com eventos (padrão de `canvas.rs:962-1001`) | desenhar nota com clique e arrasto; arrastar a borda redimensiona; Alt desliga o snap; roda com Ctrl faz zoom X à volta do cursor |
| App | testes de `update` + snapshot headless (padrão `app.rs:982-993`) | `SelectPage(Sequencer)` muda a página; `ToggleRecord` + teclas QWERTY + frames do motor simulados geram notas no clip; layout do Sequencer persiste; snapshot `sequencer.png` 1600×1000 |
| Manual | release + `spectacle` (skill) | latência percebida da gravação, scroll a 60 fps com 5000 notas |

Gate em cada PR: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets` (debug e
`--release`) com 0 avisos, e `cargo test --workspace`.

---

## 6. PRs empilhados

Cada PR sai de `feature/<anterior>`; o primeiro sai de `feature/midi-learn`.

| # | Branch | Objetivo | Ficheiros | Testes | Aceitação |
|---|---|---|---|---|---|
| 1 | `feature/seq-model` | Modelo `Song` + `SongEdit` + `.slz` v2 | `engine/src/song.rs` (novo), `engine/src/lib.rs`, `app/src/project.rs` | unitários de edição e de serde; fixture v1 | v1 abre; v2 faz round-trip; zero mudanças de comportamento |
| 2 | `feature/seq-session` | `Session` guarda o `Song`; undo unificado (`enum Revision { Graph(Graph), Song(Song) }` em vez de `Vec<Graph>`, `session.rs:90-91`); `edit_song`, `load_song` | `engine/src/session.rs`, `app/src/app.rs` (project/open) | undo intercalado; load limpa o histórico | Ctrl+Z desfaz edições de canção e de patch pela ordem certa |
| 3 | `feature/seq-routing` | Node `seq.track` + `MidiRoutes` no plano + rotas no motor + tabela de parâmetros que reestruturam | `engine/src/nodes/{seq,mod}.rs`, `plan.rs`, `compiler.rs`, `engine.rs`, `midimap.rs` (`learnable`), `session.rs` (`set_param`) | compiler; RT (g) isolamento; `assert_no_alloc` | patches existentes soam igual (os testes atuais passam); `seq.track` aparece na biblioteca |
| 4 | `feature/seq-playback` | `SongSnapshot` + `compile_song` + `SeqRuntime` (notas) + `SetSong`/`Garbage::Song` + note-offs no stop/locate | `engine/src/sequencer.rs` (novo), `engine.rs`, `session.rs` | `SeqRuntime`; RT (a)(b) | clip tocado sample-accurate; sem notas presas |
| 5 | `feature/seq-loop` | Loop com partição de chunk, `SetLoop`, telemetria de loop, re-seek em `SetSong` e BPM | `engine.rs`, `sequencer.rs`, `telemetry.rs`, `session.rs` | RT (c)(d) | loop de 1 compasso durante 10 min sem deriva |
| 6 | `feature/seq-automation` | `RtTarget`/`apply_target` partilhados com o MIDI Learn; lanes no snapshot; `TouchLane` | `midimap.rs`, `engine.rs`, `sequencer.rs` | RT (e); testes atuais de MIDI Learn | automação de cutoff audível; MIDI Learn inalterado |
| 7 | `feature/seq-page` | Página Sequencer com `pane_grid` próprio, painel Arranjo (tracks, clips, mover/redimensionar clips, mute/solo/arm, "Novo instrumento") | `app/src/{app,view,config,transport}.rs`, `app/src/sequencer/{mod,geometry,arrange}.rs` | geometry; Simulator; snapshot | a página abre; layout persiste; criar track + instrumento toca |
| 8 | `feature/piano-roll` | Piano roll em canvas: `TimeCamera`, desenhar/selecionar/mover/redimensionar/apagar, snap, pré-escuta, playhead com `Cache` | `app/src/sequencer/{piano_roll,geometry,tools}.rs` | Simulator com eventos; geometry | editar notas a 60 fps; undo por gesto |
| 9 | `feature/seq-record` | Capture ring + `TakeBuilder` + `ToggleRecord` real + overdub/substituir + gravação por volta de loop + compensação de latência | `engine.rs`, `engine/src/record.rs` (novo), `app/src/app.rs`, `transport.rs` | RT (f); `TakeBuilder`; teste de app com QWERTY | gravar com QWERTY e MIDI externo; notas na grelha esperada (± 1 ms) |
| 10 | `feature/seq-lanes` | Velocity lane, lanes de automação (UI), gravação de automação a partir de knobs e de CC learned, "Automatizar na track…" | `app/src/sequencer/lanes.rs`, `app/src/{app,canvas,inspector}.rs` | Simulator; RDP; teste de app com `CanvasMsg::Param` em gravação | knob gravado reproduz-se; overlay mostra o valor |
| 11 | `feature/seq-polish` | Quantizar/swing na UI, tabela de atalhos, seguir playhead, contagem prévia, README/roadmap | `app/src/sequencer/tools.rs`, `app.rs`, `README.md` | testes de atalhos (padrão `ctrl()` em `app.rs:1027-1029`) | todos os atalhos da 4.4 funcionam; sem conflito com o QWERTY |

Os PRs 1 a 6 entregam valor audível sem UI nova (testável por API e testes RT). Os PRs 7 e 8 podem
começar em paralelo a partir do 2, se for preciso, mas o empilhamento linear é o recomendado.

---

## 7. Riscos e questões em aberto

**Riscos**
- **Custo do `merge` multi-rota:** limitado por `MAX_EVENTS` (`engine.rs:19`); o caso comum (1 bit) não
  copia. Medir com o teste RT (a).
- **Snapshots grandes** (clips com loop expandidos): o limite é feito na compilação (ex.: 64k notas
  por track). Acima disso, expandir de forma preguiçosa por padrão + lista de clips (desenho
  alternativo já previsto: `RtClip { start, len, pattern_idx, offset }` com cursor modular).
- **Troca de snapshot a cada frame durante arrastos:** mitigada com pré-visualização local e commit no
  release (4.1).
- **IDs reciclados:** os `ParamRef` com `kind` resolvem lanes órfãs (`midimap.rs:80-86`). Os
  `seq.track` apagados deixam a track sem som e a UI mostra "sem instrumento".
- **`undo.remove(0)`** em `Vec` (`session.rs:402-404`) torna-se mais caro com `Song` grande. Passar para
  `VecDeque` no PR 2.

**Questões para decidir (máx. 5)**
1. **Encaminhamento:** node `seq.track` com máscara de rotas (recomendado) ou canal MIDI por track (exige
   filtro de canal no Poly Container e partilha canais com o hardware)?
2. **Modelo de arranjo:** padrões reutilizáveis + timeline linear (recomendado para a Fase 3) ou também
   um *clip launcher* estilo Ableton Session já nesta fase?
3. **Automação depois do stop / precedência:** manter o último valor automatizado (estilo DAW) ou
   restaurar o valor base do patch ao parar? E as lanes vivem na track (recomendado) ou num "master
   automation" global?
4. **Gravação:** compensação de latência automática (só o buffer de agendamento) ou também um offset
   manual nas definições? "Quantizar ao gravar" ligado por omissão?
5. **Limites e resolução:** `MAX_TRACKS = 16`, `MAX_LANES = 64`, `PPQ = 960` estão bem? E a aplicação
   da automação por chunk de ≤512 frames chega, ou quer-se sub-bloco de 64 frames para modulações
   rápidas?

## Decisões tomadas (2026-11-28)

1. Encaminhamento: node `seq.track` ("Track In"), um por track, ligado por cabo ao instrumento.
2. Arranjo: padrões + timeline linear; o clip launcher fica para uma fase posterior.
3. Stop: parâmetros automatizados mantêm o último valor tocado.
4. Gravação: "quantizar ao gravar" desligado por omissão (grava o tempo exato).
5. Limites: 16 tracks, 64 lanes, PPQ 960, automação aplicada ao bloco de áudio — mantidos.
