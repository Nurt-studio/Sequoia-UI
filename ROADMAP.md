# Sequoia — Plan rozwoju (roadmapa)

Stan repozytorium: `v0.1.7`, ~150k linii Rust w 28 crates, 122 testy integracyjne
w `sequoia-test`, CI na Windows (fmt/clippy/test + MSRV 1.89 + bench perf),
mdBook + strona Svelte na GitHub Pages. Brak TODO/FIXMI/todo!() w kodzie —
framework jest funkcjonalnie kompletny, więc plan dotyczy jakości, zasięgu i API.

## Diagnoza — co widać w obecnym stanie

- **Monolit facade**: `sequoia-ui` re-eksportuje wszystko bez feature gates —
  użytkownik i tak ciągnie docki, `.seq`, eksport itd.
- **CI tylko na Windows**: rendering wgpu (Vulkan/Metal/DX12), Wayland/X11 i
  budowanie pod wasm są niepokryte; MSRV check też tylko na jednym OS-ie.
- **Benchmarks istnieją, ale nie są częścią publicznego zestawu** (samo README
  to przyznaje).
- **`.seq` jest oznaczony jako experimental**, a LSP (`sequoia-seq-lsp`) nie ma
  widocznej ścieżki dystrybucji (brak release binarki / VS Code ext).
- **Dokumentacja nie jest wersjonowana** (latest = main), cookbook ma jeden
  przepis, brak migracji i changeloga dla użytkowników.
- **Brak wydawanego release'a** — nie widać tagów/warsztatu release,
  CHANGELOG ani zautomatyzowanego publishu na crates.io (`scripts/publish.ps1`
  sugeruje ręczny proces).
- **Testy jednostkowe rozłożone nierównomiernie** — `sequoia-view`/`elements`
  mają coverage przez `sequoia-test`, ale `core`, `platform`, `style`, `seq`
  praktycznie zero własnych unit testów.

---

## Faza 0 — Higiena repo (1–2 tygodnie, niskie ryzyko)

Cel: zanim cokolwiek dodamy, ustalić twarde fundamenty procesu.

- [ ] `CHANGELOG.md` w formacie Keep a Changelog + zasada "każdy PR z wpisem".
- [ ] Tagi release i GitHub Releases z listą zmian; `cargo publish` z CI
      (workflow po tagu) zamiast ręcznego skryptu PowerShell.
- [ ] CI na trzech OS-ach: matryża `windows / ubuntu / macos` dla
      `cargo test --workspace` (przynajmniej build + headless testy).
- [ ] Job `cargo fmt`/`clippy` przenieść na Linux (szybszy), Windows zostawić
      tam, gdzie potrzebne są testy platformowe.
- [ ] Uzupełnić unit testy w crate'ach bez nich: `sequoia-core` (geometria,
      kolory, render list), `sequoia-style` (tematy/stany), `sequoia-seq`
      (parser — fuzzing `cargo-fuzz` dla gramatyki).
- [ ] Zewnętrzna audyt zależności: `cargo deny check` już jest (`deny.toml`) —
      dodać go do CI.

## Faza 1 — Feature flags i lekki rdzeń (2–4 tygodnie)

Cel: `sequoia-ui` jako facade z opcjonalnymi modułami.

- [ ] Zdefiniować features: `default = ["widgets", "animation", "hotkey"]` oraz
      opcjonalne: `dock`, `seq`, `export`, `assets-svg`, `notifications`,
      `clipboard`, `file-dialogs`.
- [ ] Rdzeń "must-have" (core/reactive/view/layout/render/text/platform) musi
      kompilować się bez żadnego feature'a opcjonalnego.
- [ ] Sprawdzić czasy kompilacji przed/po (skrypt w `scripts/`, wyniki w docs).
- [ ] Udokumentować macierz feature→crate w README i w booku.

## Faza 2 — Stabilizacja API → cel 0.2 / 1.0-beta (1–2 miesiące)

Cel: zamrozić publiczny API, żeby ludzie pisali aplikacje "na poważnie".

- [ ] Przegląd API facade: usunąć/przenieść do `#[doc(hidden)]` rzeczy, które
      przeciekły z crate'ów wewnętrznych.
- [ ] Konwencje nazewnictwa builderów jednolicie (`.on_*`, `.with_*`).
- [ ] `prelude` ograniczony i udokumentowany.
- [ ] Decyzja dot. `.seq`: albo stabilizujemy format (specyfikacja semantyki,
      walidator, golden testy — część już jest w `sequoia-test`) i publikujemy
      `sequoia-seq-lsp` jako binary release + prostą wtyczkę VS Code (config +
      highlighting, potem pełny LSP), albo officially deprecate i usuwamy.
      Rekomendacja: stabilizować — to wyróżnik względem konkurencji.
- [ ] Error handling: spójny typ błędu aplikacji zamiast `expect` w quickście.
- [ ] Napisać `docs/src/guides/migration-0.1-to-0.2.md` i politykę deprecacji
      (np. `#[deprecated]` + minimum jeden minor).

## Faza 3 — Wydajność i diagnostyka (równolegle z Fazą 2)

Cel: obietnice z README stać się mierzalnym kontraktem CI.

- [ ] Wyodrębnić harness benchmarków (lista 3000 wierszy, damage culling,
      glyph cache) jako publiczny crate/example + dokument "jak mierzyć".
- [ ] Baseline per-platform (Linux/integrated GPU, Windows, macOS) zapisywany
      jako artefakt CI; alert przy regresji >X%.
- [ ] Devtools w frameworku: overlay pokazujący liczbę rebuildów sygnałów,
      dirty views, czasy layout/passów (naturalne użycie `sequoia-reactive`).
- [ ] Profiling hooks (`tracing` feature) wokół frame loopa.

## Faza 4 — Zasięg platform (2–3 miesiące, największy koszt)

Cel: wyjść poza desktop.

- [ ] **WASM/web target**: `sequoia-render` przez wgpu/WebGPU + platform abstractions
      w `sequoia-platform` (podejścia: `winit`+`web-sys`; ocenić najpierw ile
      kodu desktopowego da się reuse'ować). To także domyka lukę, którą dziś
      częściowo zakleja strona promocyjna w Svelte.
- [ ] **Android/iOS** — decyzja go/no-go po WASM (wspólny mianownik: wgpu +
      winit + touch). Jeśli go: osobny spike 1-tygodniowy, potem soft-keyboard/IME.
- [ ] Mobile input: gesty, touch scrolling z inercją, hit-testing palcem
      (min. rozmiary celów) — niezależnie od OS-a przyda się na desktopie
      z touchscreenem.
- [ ] AccessKit: przejrzeć luki (book ma `concepts/accessibility.md` — zweryfikować
      pokrycie widgetów z `sequoia-elements`, dodać testy screen-reader snapshots).

## Faza 5 — Ekosystem i społeczność (ciągłe, po 0.2)

Cel: framework, którego da się używać bez zaglądania do źródeł.

- [ ] Wersjonowanie mdBooka (gałęzie `release/0.1`, przełącznik wersji).
- [ ] Cookbook: rozbudować z 1 przepisu do ~10 (tabele z wirtualizacją,
      formularz z walidacją async, motyw światły/ciemny, undo/redo store,
      drag&drop między oknami, PNG export batch, embed raw wgpu, `.seq` + host).
- [ ] Gallery: mini-appki budowane headless i renderowane do PNG w CI
      (`sequoia-export` już to pozwala robić) — sekcja na stronie.
- [ ] Szablon startowy: `cargo generate` / `cargo new --template`.
- [ ] Issue templates + labelki `good first issue` (showcase/paint nadają się
      jako źródło zadań).
- [ ] LICENSE: dodać `LICENSE-APACHE` albo zmienić nagłówki (obecnie tylko MIT —
      spójne, ale warto świadomie zdecydować przed 1.0).

---

## Priorytety w skrócie

| # | Zadanie | Dlaczego teraz | Ryzyko |
|---|---------|----------------|--------|
| 1 | Feature flags (Faza 1) | Dotyczy każdego użytkownika, taniej zrobić przed stabilizacją API | nisko |
| 2 | Release process + changelog (Faza 0) | Bez tego każda kolejna wersja będzie bolesna | bardzo nisko |
| 3 | Multi-OS CI (Faza 0) | Obecnie "działa na Windows" ≠ "działa wszędzie" | nisko |
| 4 | Stabilizacja API + decyzja o `.seq` (Faza 2) | Warunek konieczny do 1.0 | średnio |
| 5 | Benchmarks w CI + devtools (Faza 3) | Różnicuje na tle egui/iced/slint | średnio |
| 6 | WASM (Faza 4) | Największy wzrost zasięgu, największy koszt | wysoko |

## Proponowany pierwszy tydzień (konkret)

1. Dodać joby Linux/macOS do `tests.yml` (build + `cargo test -p sequoia-test`
   headless) i `cargo deny` — zmiana wyłącznie w `.github/workflows`.
2. Dodać tagi release (repo nie ma żadnych tagów, mimo wersji 0.1.7 na
   crates.io) i oprzeć publish o tag v*.*.*.
3. Utworzyć `CHANGELOG.md` z wpisem dla 0.1.7 i wsteczną notką.
4. Spike feature-flagów: spróbować wyłączyć `dock` + `seq` z facade'a
   (proof of concept w branchu, bez merge'owania).
5. Przenieść harness benchmarków z README do `crates/sequoia-test` jako
   oficjalny `bench` example.
