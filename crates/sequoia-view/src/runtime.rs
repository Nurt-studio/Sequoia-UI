//! Retained-tree runtime: measure/arrange/paint/event walks over the arena.
//!
//! # Panic isolation contract
//!
//! User view code (`body`, `children_override`, `measure`, `arrange`,
//! `paint_self`, event handlers, lifecycle hooks) runs under
//! `catch_unwind`. A panic in one view is caught, recorded in
//! [`Runtime::errors`] with the phase label (e.g. `"measure panicked"`),
//! and that subtree is skipped or treated as empty/leaf for this frame —
//! siblings and the rest of the tree keep working. Library code must not
//! assume a callback cannot panic, and must not hold a `RefCell` borrow
//! across a callback.
//!
//! Public query APIs (`children`, `child_at`, `rect_of`, …) therefore use
//! `try_borrow` with a neutral fallback (`None`/empty): they are routinely
//! called from user callbacks while the runtime itself holds borrows, and
//! a failed borrow must degrade, not panic. Internal mutation paths use
//! scoped borrows and copy data out before invoking user code.
//!
//! Signals are `!Send`: the runtime lives on the UI thread, so borrows are
//! thread-local by construction.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::panic::AssertUnwindSafe;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use crate::dnd::{
    ActiveDrag, DragEnd, DragId, DragOptions, DragPayload, DragSession, DropPosition, PendingDrag,
    exceeded_threshold, grab_offset, preview_origin,
};
use crate::overlay::{
    Anchor, InputMode, OverlayEntry, OverlayId, OverlayLayer, OverlayStore, compute_position,
};
use sequoia_core::{
    Constraints, Dirty, Edges, Length, Point, Rect, RenderList, ShaderId, Size, Transform, Vec2,
    WindowId,
};
use sequoia_input::{
    CursorIcon, DOUBLE_CLICK_MAX_DISTANCE, DOUBLE_CLICK_MAX_INTERVAL_MS, Event, EventPhase,
    ImeEvent, Key, KeyEvent, Modifiers, PenTool, PointerButton, PointerEvent,
};
use sequoia_layout::{
    Align, Axis, ContainerStyle, Direction, Dock, DockStyle, FlexItem, GridPlacement, GridStyle,
    LayoutCtx, LayoutStyle, MasonryStyle, Overflow, Track, WrapStyle, clamp_to, distribute_flex,
    dock_layout_order, dock_thickness, masonry_assign, masonry_column_width, resolve_cross,
    resolve_dock, resolve_flex_basis, resolve_main, resolve_tracks, sanitize_gap, track_offsets,
    wrap_lines,
};
use sequoia_reactive::{Environment, ReadSet, Signal, Watcher, capture_reads, flush_effects};
use sequoia_style::{Theme, VisualState};
use sequoia_text::TextSystem;

use crate::any::{AnyView, ErasedView};
use crate::cache::{LayerCache, LayerKey, LayerStamp};
use crate::clock::FrameClock;
use crate::live::{AnimSpec, AnimState, Live, Prop, SpringSpec};
use crate::paint_region::CullCtx;
use crate::surface::SurfaceDraw;
use crate::view::{EventCtx, PaintCtx, View};

/// Maximum element nesting the recursive walks (hit-test and paint) follow.
///
/// A cyclic or pathologically deep tree used to overflow the stack; past this
/// depth the subtree is skipped and the error is logged.
const MAX_TREE_WALK_DEPTH: usize = 128;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct ElementId {
    pub(crate) index: u32,
    pub(crate) generation: u32,
}

impl ElementId {
    /// Stable key that includes the arena generation, for cache invalidation.
    pub fn key(self) -> u64 {
        (u64::from(self.generation) << 32) | u64::from(self.index)
    }

    /// Rebuilds an id from its [`key`](Self::key).
    ///
    /// The result is only valid while the element is still alive; callers
    /// resolve it against a runtime before using it.
    pub fn from_key(key: u64) -> Self {
        Self {
            index: key as u32,
            generation: (key >> 32) as u32,
        }
    }
}

#[cfg(debug_assertions)]
thread_local! {
    /// Element keys already reported by the collapsed-fill diagnostic.
    static COLLAPSE_WARNED: RefCell<HashSet<u64>> = RefCell::new(HashSet::new());
}

#[derive(Clone, Copy)]
struct PaintPass<'a> {
    env: &'a Environment,
    hover_chain: &'a [ElementId],
    session: &'a RefCell<PaintSession>,
}

/// Layer-cache side effects of one paint pass.
///
/// The prefetch pass paints placeholder shapes, so its captures and counters
/// are kept only when no shape was missing; committing them otherwise would
/// cache incomplete layers.
#[derive(Default)]
struct PaintSession {
    layer_hits: u64,
    layer_misses: u64,
    captures: Vec<(LayerKey, LayerStamp, RenderList)>,
}

impl PaintPass<'_> {
    fn hovered_subtree(&self, id: ElementId) -> bool {
        self.hover_chain.contains(&id)
    }
}

pub trait ViewState: 'static + Default {}
impl<T: Default + 'static> ViewState for T {}

const MAX_ERRORS: usize = 64;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Stats {
    pub mounts: u64,

    pub unmounts: u64,

    pub rebuilds: u64,

    pub measure_invalidations: u64,

    pub errors: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RuntimeError {
    pub element: ElementId,

    pub type_name: String,

    pub message: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct InteractState {
    pub hovered: Option<ElementId>,

    pub pressed: Option<ElementId>,

    pub captured: Option<ElementId>,

    pub focus: Option<ElementId>,

    pub cursor: Point,

    pub pointer_seen: bool,
}

struct Element {
    parent: Option<ElementId>,
    key: u64,
    children: Vec<ElementId>,
    view: Option<Rc<dyn ErasedView>>,
    watcher: Option<Watcher>,
    reads: ReadSet,
    dirty: Dirty,
    revision: u64,
    rect: Cell<Rect>,
    /// False while layout culls this subtree past the visible main axis.
    laid_out: Cell<bool>,
    /// Effective layout direction resolved during arrange.
    direction: Cell<Direction>,
}

#[derive(Default)]
struct Arena {
    slots: Vec<Option<Element>>,
    generations: Vec<u32>,
    free: Vec<u32>,
}

impl Arena {
    fn get(&self, id: ElementId) -> Option<&Element> {
        let i = id.index as usize;
        if self.generations.get(i)? != &id.generation {
            return None;
        }
        self.slots.get(i)?.as_ref()
    }
    fn get_mut(&mut self, id: ElementId) -> Option<&mut Element> {
        let i = id.index as usize;
        if self.generations.get(i)? != &id.generation {
            return None;
        }
        self.slots.get_mut(i)?.as_mut()
    }
    fn alloc_slot(&mut self) -> (u32, u32) {
        match self.free.pop() {
            Some(i) => (i, self.generations[i as usize]),
            None => {
                let i = self.slots.len() as u32;
                self.slots.push(None);
                self.generations.push(0);
                (i, 0)
            }
        }
    }
    fn free_slot(&mut self, slot: u32) {
        self.slots[slot as usize] = None;
        self.generations[slot as usize] = self.generations[slot as usize].wrapping_add(1);
        self.free.push(slot);
    }
    fn alive(&self) -> usize {
        self.slots.iter().filter(|s| s.is_some()).count()
    }
}

/// Constraint variants kept per element. Layout probes children with both a
/// bounded and an unbounded max size; a single entry would be overwritten by
/// the second probe and force a full re-measure on every frame.
const MAX_MEASURE_VARIANTS: usize = 4;

/// Measure-cache slot for one arena index.
///
/// Slots live in a `Vec` indexed by `ElementId::index` instead of a
/// `HashMap<ElementId, _>`: layout probes the cache several times per element
/// per pass, and hashing every lookup cost more than the measurement it
/// saved on large trees. A slot whose stored id no longer matches (the
/// arena slot was freed and reused under a new generation) reads as empty.
#[derive(Default)]
struct MeasureSlot {
    id: Option<ElementId>,
    entries: Vec<MeasureEntry>,
}

impl MeasureSlot {
    fn entries_for(&mut self, el: ElementId) -> &mut Vec<MeasureEntry> {
        if self.id != Some(el) {
            self.id = Some(el);
            self.entries.clear();
        }
        &mut self.entries
    }

    fn entries_get(&mut self, el: ElementId) -> Option<&mut Vec<MeasureEntry>> {
        (self.id == Some(el)).then_some(&mut self.entries)
    }
}

fn measure_slot(slots: &mut [MeasureSlot], el: ElementId) -> Option<&mut MeasureSlot> {
    slots.get_mut(el.index as usize)
}

fn measure_slot_grow(slots: &mut Vec<MeasureSlot>, el: ElementId) -> &mut MeasureSlot {
    let idx = el.index as usize;
    if slots.len() <= idx {
        slots.resize_with(idx + 1, MeasureSlot::default);
    }
    &mut slots[idx]
}

fn clear_all_measures(slots: &mut [MeasureSlot]) {
    for slot in slots {
        slot.entries.clear();
    }
}

/// Per-element cache for the subtree scans behind flex layout
/// (`subtree_has_wrap_axis` / `subtree_redistributes`). Indexed by arena
/// slot like [`MeasureSlot`]; `stamp` is the layout pass that filled the
/// values (`-1` = unknown, otherwise 0/1), so a pass bump invalidates the
/// whole cache without clearing the `Vec`.
#[derive(Clone, Copy)]
struct WrapSlot {
    generation: u32,
    stamp: u64,
    vals: [i8; 3],
}

impl Default for WrapSlot {
    fn default() -> Self {
        Self {
            generation: u32::MAX,
            stamp: 0,
            vals: [-1; 3],
        }
    }
}

/// One child's pre-distribution flex data, computed by `measure_children`
/// and reused by `arrange_children_linear` / `arrange_children_wrapped`
/// within the same layout pass.
#[derive(Clone, Copy)]
#[allow(dead_code)]
struct FlexInfo {
    child: ElementId,
    orig: usize,
    base: f32,
    grow: f32,
    shrink: f32,
    cross: f32,
    min: f32,
    max: f32,
    cs: LayoutStyle,
}

/// Results of one container's measure phase, kept for arrange.
///
/// A scratch entry is validated by layout epoch (bumped on every rebuild
/// and environment change), available size, the children snapshot, a
/// clean-dirty scan, and a per-child style comparison — the same inputs
/// the measure cache keys on, so a hit is safe across passes, not just
/// within one. `styles` is parallel to `children` (all children, absolute
/// included, so flow membership flips are caught too).
#[derive(Clone)]
struct FlexScratch {
    epoch: u64,
    axis: Axis,
    wrap: bool,
    avail_main: f32,
    avail_cross: f32,
    children: Vec<ElementId>,
    styles: Vec<LayoutStyle>,
    infos: Vec<FlexInfo>,
    /// Index into `children` where main-axis culling cut the flow, if any.
    cut: Option<usize>,
}

#[derive(Clone)]
struct GridScratch {
    epoch: u64,
    avail: Size,
    children: Vec<ElementId>,
    styles: Vec<LayoutStyle>,
    cells: Vec<(usize, usize, usize, usize)>,
    child_sizes: Vec<Option<Size>>,
    widths: Vec<f32>,
    heights: Vec<f32>,
    xs: Vec<f32>,
    ys: Vec<f32>,
}

#[derive(Clone)]
struct WrapScratch {
    epoch: u64,
    axis: Axis,
    avail_main: f32,
    children: Vec<ElementId>,
    styles: Vec<LayoutStyle>,
    mains: Vec<f32>,
    crosses: Vec<f32>,
    ids: Vec<ElementId>,
    lines: Vec<(usize, usize)>,
}

enum LayoutScratch {
    Flex(FlexScratch),
    Grid(GridScratch),
    Wrap(WrapScratch),
}

#[derive(Clone)]
struct MeasureEntry {
    constraints: Constraints,
    style: LayoutStyle,
    container: Option<ContainerStyle>,

    grid: Option<GridStyle>,
    placements: Vec<GridPlacement>,

    dock: Option<DockStyle>,

    wrap: Option<WrapStyle>,
    masonry: Option<MasonryStyle>,
    children_len: usize,
    size: Size,
    /// Value of `Inner::measure_clock` at the last hit or store.
    last_use: u64,
}

struct DispatchCells {
    stopped: Cell<bool>,
    handled: Cell<bool>,
    capture_req: Cell<Option<ElementId>>,
    release_req: Cell<bool>,
    focus_req: Cell<bool>,
}

impl DispatchCells {
    fn new() -> Self {
        Self {
            stopped: Cell::new(false),
            handled: Cell::new(false),
            capture_req: Cell::new(None),
            release_req: Cell::new(false),
            focus_req: Cell::new(false),
        }
    }
}

struct Inner {
    arena: RefCell<Arena>,
    queue: RefCell<Vec<ElementId>>,
    root: Cell<Option<ElementId>>,
    stats: Cell<Stats>,
    measures: RefCell<Vec<MeasureSlot>>,
    interact: Cell<InteractState>,
    environment: RefCell<Environment>,

    env_listener: RefCell<Option<sequoia_reactive::Listener>>,

    redraw: RefCell<Option<Box<dyn Fn()>>>,
    redraw_armed: Cell<bool>,
    surfaces: RefCell<Vec<SurfaceDraw>>,
    overlays: RefCell<OverlayStore>,

    pending_drag: RefCell<Option<PendingDrag>>,

    active_drag: RefCell<Option<ActiveDrag>>,

    next_drag_id: Cell<u64>,

    viewport: Cell<Rect>,

    root_fill: Cell<bool>,

    window_size: Signal<Size>,

    scale: Cell<f32>,

    /// Base layout direction; subtrees can override it through their style.
    direction: Cell<Direction>,

    /// Content box of the container whose children are being arranged. Used
    /// to mirror child placements when the direction is RTL.
    mirror_frame: Cell<Option<Rect>>,

    safe_insets: Cell<Edges>,

    errors: RefCell<Vec<RuntimeError>>,

    errors_seq: Signal<u64>,

    stylus_pressure: Cell<f32>,

    stylus_tool: Cell<PenTool>,

    touches: RefCell<HashMap<u64, Point>>,

    /// Last pointer press, for double-click synthesis in `pointer_down`.
    last_click: Cell<Option<(PointerButton, Point, Instant, u32)>>,

    shapes: sequoia_draw::ShapeCache,

    window: Cell<WindowId>,

    wrap_cache: RefCell<Vec<WrapSlot>>,

    /// Monotonic layout-pass counter. Bumped once per `layout_once`; stamps
    /// the wrap cache and the measure→arrange scratch entries so stale
    /// results from an earlier pass read as misses without clearing.
    layout_pass: Cell<u64>,

    /// Per-container results computed during the measure phase of the
    /// current pass and reused by arrange (flex infos, grid tracks/cells,
    /// wrap lines). Keyed by container element; validated by pass stamp,
    /// available size, and the children snapshot.
    layout_scratch: RefCell<HashMap<ElementId, LayoutScratch>>,

    live_anims: RefCell<HashMap<(ElementId, u64), AnimState>>,

    clock: Cell<FrameClock>,

    damage: RefCell<crate::damage::DamageTracker>,

    layers: RefCell<LayerCache>,
    layer_hits: Cell<u64>,
    layer_misses: Cell<u64>,

    states: RefCell<HashMap<ElementId, Box<dyn Any>>>,

    layout_epoch: Cell<u64>,

    layout_dirty: Cell<bool>,

    measure_calls: Cell<u64>,
    measure_hits: Cell<u64>,
    measure_ns: Cell<u64>,
    arrange_ns: Cell<u64>,

    /// Monotonic stamp for measure-entry recency (`MAX_MEASURE_VARIANTS`).
    measure_clock: Cell<u64>,

    scoped_cancels: RefCell<HashMap<ElementId, Vec<Box<dyn FnOnce()>>>>,

    shader_ids: RefCell<HashMap<String, ShaderId>>,

    next_shader_id: Cell<u32>,
}

impl Inner {
    fn schedule(&self, id: ElementId) {
        let view = self.arena.borrow().get(id).and_then(|e| e.view.clone());
        if let Some(v) = &view {
            // A tracked signal changed, so anything the view cached while
            // building is stale. The rebuild below refills it.
            v.invalidate_cache_erased();
        }
        let dirty = view
            .as_ref()
            .map(|v| v.signal_dirty_erased())
            .unwrap_or(Dirty::LAYOUT | Dirty::CHILDREN);
        self.mark(id, dirty);
    }

    fn mark(&self, id: ElementId, flags: Dirty) {
        if flags.is_empty() {
            return;
        }
        if flags.needs_repaint() {
            self.bump_revision(id);
        }
        let (newly, rect) = {
            let mut arena = self.arena.borrow_mut();
            match arena.get_mut(id) {
                Some(e) => {
                    let was = e.dirty;
                    e.dirty |= flags;
                    (was.is_empty(), e.rect.get())
                }
                None => return,
            }
        };
        if newly {
            self.queue.borrow_mut().push(id);
        }

        let repaint = flags.needs_repaint();
        {
            let mut damage = self.damage.borrow_mut();
            damage.mark(flags);
            if repaint {
                damage.mark_rect(rect);
            }
        }

        // A coarse update marks thousands of elements in one frame; the host
        // only needs one wake-up, not one per element. Painting re-arms this.
        if repaint
            && !self.redraw_armed.replace(true)
            && let Some(h) = self.redraw.borrow().as_ref()
        {
            h();
        }
    }

    fn bump_revision(&self, id: ElementId) {
        let mut arena = self.arena.borrow_mut();
        let mut cur = Some(id);
        let mut walked = 0u32;
        while let Some(c) = cur {
            let Some(e) = arena.get_mut(c) else {
                break;
            };
            e.revision = e.revision.wrapping_add(1);
            cur = e.parent;
            walked += 1;
            if walked > 4096 {
                break;
            }
        }
    }
}

#[derive(Clone)]
pub struct Runtime {
    inner: Rc<Inner>,
}

impl Default for Runtime {
    fn default() -> Self {
        Self::new()
    }
}

impl Runtime {
    pub fn new() -> Self {
        Self {
            inner: Rc::new(Inner {
                arena: RefCell::default(),
                queue: RefCell::default(),
                root: Cell::new(None),
                stats: Cell::new(Stats::default()),
                measures: RefCell::new(Vec::new()),
                interact: Cell::new(InteractState::default()),
                environment: RefCell::new(Environment::new()),
                env_listener: RefCell::new(None),
                shapes: sequoia_draw::ShapeCache::default(),
                redraw: RefCell::new(None),
                redraw_armed: Cell::new(false),
                surfaces: RefCell::new(Vec::new()),
                overlays: RefCell::default(),
                pending_drag: RefCell::new(None),
                active_drag: RefCell::new(None),
                next_drag_id: Cell::new(0),
                viewport: Cell::new(Rect::ZERO),
                root_fill: Cell::new(false),
                window_size: Signal::new(Size::ZERO),
                scale: Cell::new(1.0),
                direction: Cell::new(Direction::Ltr),
                mirror_frame: Cell::new(None),
                safe_insets: Cell::new(Edges::ZERO),
                errors: RefCell::new(Vec::new()),
                errors_seq: Signal::new(0),
                stylus_pressure: Cell::new(1.0),
                stylus_tool: Cell::new(PenTool::Mouse),
                touches: RefCell::new(HashMap::new()),
                last_click: Cell::new(None),
                window: Cell::new(WindowId::PRIMARY),
                wrap_cache: RefCell::new(Vec::new()),
                layout_pass: Cell::new(0),
                layout_scratch: RefCell::new(HashMap::new()),
                live_anims: RefCell::new(HashMap::new()),
                clock: Cell::new(FrameClock::new()),
                damage: RefCell::new(crate::damage::DamageTracker::new()),
                layers: RefCell::new(LayerCache::new(32)),
                layer_hits: Cell::new(0),
                layer_misses: Cell::new(0),
                states: RefCell::new(HashMap::new()),
                layout_epoch: Cell::new(0),
                layout_dirty: Cell::new(true),
                measure_calls: Cell::new(0),
                measure_hits: Cell::new(0),
                measure_ns: Cell::new(0),
                arrange_ns: Cell::new(0),
                measure_clock: Cell::new(0),
                scoped_cancels: RefCell::new(HashMap::new()),
                shader_ids: RefCell::new(HashMap::new()),
                next_shader_id: Cell::new(0),
            }),
        }
    }

    /// Associates a shader name with a backend [`ShaderId`].
    pub fn register_shader_id_with(&self, name: impl Into<String>, id: ShaderId) {
        self.inner.shader_ids.borrow_mut().insert(name.into(), id);
    }

    /// Registers a shader name and returns a stable headless [`ShaderId`].
    pub fn register_shader_id(&self, name: impl Into<String>) -> ShaderId {
        let name = name.into();
        if let Some(id) = self.inner.shader_ids.borrow().get(&name).copied() {
            return id;
        }
        let id = ShaderId::new(self.inner.next_shader_id.get());
        self.inner
            .next_shader_id
            .set(self.inner.next_shader_id.get() + 1);
        self.inner.shader_ids.borrow_mut().insert(name, id);
        id
    }

    /// Looks up a registered shader name.
    pub fn shader_id(&self, name: &str) -> Option<ShaderId> {
        self.inner.shader_ids.borrow().get(name).copied()
    }

    /// Names of every shader registered on this runtime, sorted.
    pub fn shader_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.inner.shader_ids.borrow().keys().cloned().collect();
        names.sort();
        names
    }

    /// Whether a shader with `name` is registered.
    pub fn has_shader(&self, name: &str) -> bool {
        self.inner.shader_ids.borrow().contains_key(name)
    }

    pub fn window_id(&self) -> WindowId {
        self.inner.window.get()
    }

    pub fn set_window_id(&self, id: WindowId) {
        self.inner.window.set(id);
    }

    pub fn window_size(&self) -> Signal<Size> {
        self.inner.window_size.clone()
    }

    pub fn window_size_value(&self) -> Size {
        self.inner.window_size.get_untracked()
    }

    pub fn window_rect(&self) -> Rect {
        self.inner.viewport.get()
    }

    pub fn viewport_rect(&self) -> Rect {
        self.inner.viewport.get()
    }

    pub fn set_root_fill(&self, enabled: bool) {
        if self.inner.root_fill.get() == enabled {
            return;
        }
        self.inner.root_fill.set(enabled);
        self.inner.layout_dirty.set(true);
        self.mark_full_damage();
    }

    pub fn scale(&self) -> f32 {
        self.inner.scale.get()
    }

    pub fn set_scale(&self, scale: f32) {
        let s = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        if self.inner.scale.get() == s {
            return;
        }
        self.inner.scale.set(s);
        self.mark_full_damage();
    }

    /// Base layout direction for every window subtree.
    pub fn direction(&self) -> Direction {
        self.inner.direction.get()
    }

    /// Sets the base layout direction and relayouts on the next frame.
    pub fn set_direction(&self, direction: Direction) {
        if self.inner.direction.get() == direction {
            return;
        }
        self.inner.direction.set(direction);
        self.inner.layout_dirty.set(true);
        self.mark_full_damage();
    }

    /// Effective layout direction of an element after the last arrange.
    pub fn direction_of(&self, el: ElementId) -> Direction {
        self.inner
            .arena
            .borrow()
            .get(el)
            .map(|e| e.direction.get())
            .unwrap_or_else(|| self.inner.direction.get())
    }

    pub fn safe_insets(&self) -> Edges {
        self.inner.safe_insets.get()
    }

    pub fn set_safe_insets(&self, insets: Edges) {
        if self.inner.safe_insets.get() == insets {
            return;
        }
        self.inner.safe_insets.set(insets);
        self.inner.layout_dirty.set(true);
        self.mark_full_damage();
    }

    pub fn set_environment(&self, env: Environment) {
        *self.inner.environment.borrow_mut() = env.clone();
        self.inner.layout_dirty.set(true);
        // `layout_style_ctx` reads the environment (theme font size, etc.), so
        // every cached measurement is stale now.
        clear_all_measures(&mut self.inner.measures.borrow_mut());
        self.inner
            .layout_epoch
            .set(self.inner.layout_epoch.get().wrapping_add(1));
        self.mark_full_damage();
        let weak = Rc::downgrade(&self.inner);
        *self.inner.env_listener.borrow_mut() = Some(env.on_change(move || {
            if let Some(inner) = weak.upgrade() {
                inner.layout_dirty.set(true);
                clear_all_measures(&mut inner.measures.borrow_mut());
                inner
                    .layout_epoch
                    .set(inner.layout_epoch.get().wrapping_add(1));
                inner.layers.borrow_mut().invalidate_all();
                inner.damage.borrow_mut().mark_full();
                if let Some(h) = inner.redraw.borrow().as_ref() {
                    h();
                }
            }
        }));
    }

    pub fn set_redraw_hook(&self, hook: impl Fn() + 'static) {
        *self.inner.redraw.borrow_mut() = Some(Box::new(hook));
    }

    fn request_redraw(&self) {
        self.inner.damage.borrow_mut().mark(Dirty::PAINT);
        if let Some(h) = self.inner.redraw.borrow().as_ref() {
            h();
        }
    }

    pub fn request_frame(&self) {
        self.inner.damage.borrow_mut().request_frame();
        self.request_redraw();
    }

    /// Mark an element as damaged. Uses its current bounds for partial repaint.
    pub(crate) fn mark_damage(&self, el: ElementId, flags: Dirty) {
        let repaint = flags.needs_repaint();
        if repaint {
            self.inner.bump_revision(el);
        }
        let rect = if repaint { self.rect_of(el) } else { None };
        let mut damage = self.inner.damage.borrow_mut();
        damage.mark(flags);
        if let Some(rect) = rect {
            damage.mark_rect(rect);
        }
    }

    /// Mark the whole viewport as damaged (resize, DPI, theme, root swap).
    pub fn mark_full_damage(&self) {
        self.inner.layers.borrow_mut().invalidate_all();
        self.inner.damage.borrow_mut().mark_full();
    }

    /// Drops all cached layer snapshots.
    pub fn clear_layer_cache(&self) {
        self.inner.layers.borrow_mut().invalidate_all();
    }

    /// Returns `(hits, misses)` for the layer cache.
    pub fn layer_cache_stats(&self) -> (u64, u64) {
        (self.inner.layer_hits.get(), self.inner.layer_misses.get())
    }

    pub fn needs_frame(&self) -> bool {
        self.inner.damage.borrow().needs_frame()
    }

    pub fn damage_flags(&self) -> Dirty {
        self.inner.damage.borrow().flags()
    }

    pub fn damage_rect(&self) -> Option<Rect> {
        self.inner.damage.borrow().paint_region()
    }

    /// Returns the disjoint damage regions for the next frame.
    ///
    /// `None` means a full repaint. Overlapping marks are merged, and a
    /// bounded set of regions is kept so a backend can scissor each one
    /// without unbounded work.
    pub fn damage_regions(&self) -> Option<Vec<Rect>> {
        self.inner.damage.borrow().paint_regions()
    }

    pub fn damage_stats(&self) -> (u64, u64) {
        let damage = self.inner.damage.borrow();
        (damage.frames_painted(), damage.frames_skipped())
    }

    /// Paint only when something changed since the previous frame.
    ///
    /// A frame is skipped when there is no pending animation request and the
    /// accumulated flags do not require pixels (`Dirty::needs_repaint`).
    /// Bookkeeping-only flags (`HIT_TEST`, `DATA`) are discarded by the skip.
    /// Returns [`crate::FrameOutcome::Skipped`] without building a render list.
    pub fn paint_if_dirty(
        &self,
        list: &mut RenderList,
        text: &mut TextSystem,
    ) -> crate::damage::FrameOutcome {
        let had_motion = self.inner.damage.borrow_mut().take_motion();
        if !had_motion && self.inner.damage.borrow().is_empty() {
            self.inner.damage.borrow_mut().record_skipped();
            return crate::damage::FrameOutcome::Skipped;
        }
        // Motion no longer wipes the layer cache: `advance_clock` marked the
        // animated elements' boxes, and bumping their revision invalidates the
        // ancestor layers that contain them.
        self.paint_region(list, text, CullCtx::ENABLED);
        self.inner.damage.borrow_mut().after_paint();
        crate::damage::FrameOutcome::Painted
    }

    /// Snapshot of the frame clock used by every view animation.
    pub fn clock(&self) -> FrameClock {
        self.inner.clock.get()
    }

    pub fn now(&self) -> std::time::Instant {
        self.inner.clock.get().now()
    }

    pub fn elapsed_secs(&self) -> f32 {
        self.inner.clock.get().elapsed_secs()
    }

    pub fn frame_dt_secs(&self) -> f32 {
        self.inner.clock.get().dt_secs()
    }

    pub fn reduced_motion(&self) -> bool {
        self.inner.clock.get().reduced_motion()
    }

    pub fn set_reduced_motion(&self, reduced: bool) {
        let mut c = self.inner.clock.get();
        if c.reduced_motion() == reduced {
            return;
        }
        c.set_reduced_motion(reduced);
        self.inner.clock.set(c);
        self.inner.layout_dirty.set(true);
        self.request_redraw();
    }

    pub fn set_animation_speed(&self, speed: f32) {
        let mut c = self.inner.clock.get();
        c.set_speed(speed);
        self.inner.clock.set(c);
        self.request_redraw();
    }

    pub fn animation_speed(&self) -> f32 {
        self.inner.clock.get().speed()
    }

    /// Switch to explicit time control. Hosts and tests can then call
    /// [`Runtime::advance_for_test`] without coupling to wall time.
    pub fn set_manual_clock(&self, manual: bool) {
        let mut c = self.inner.clock.get();
        c.set_manual(manual);
        self.inner.clock.set(c);
    }

    /// Advance the shared clock by an exact duration.
    ///
    /// This also flips the clock into manual mode, so subsequent `tick` calls
    /// do not advance it from the wall clock.
    pub fn advance_for_test(&self, dt: std::time::Duration) {
        let mut c = self.inner.clock.get();
        c.set_manual(true);
        c.advance_by(dt);
        self.inner.clock.set(c);
        self.invalidate_animated_layout();
        self.mark_animated_damage();
    }

    pub fn reset_clock(&self) {
        let mut c = self.inner.clock.get();
        c.reset();
        self.inner.clock.set(c);
        self.invalidate_animated_layout();
    }

    /// Flags animated sizes and invalidates the measurements they change.
    ///
    /// Animated sizes feed `layout_style_ctx`, so the cached measurement of the
    /// animated element and of its ancestors is stale. Only those chains are
    /// dropped: clearing the whole map made every other element — and every
    /// text run in the scene — measure and shape again on each animated frame.
    /// When most of the tree animates at once every entry misses anyway, and
    /// walking thousands of chains costs more than the reset it replaces, so
    /// that case still clears the map.
    fn invalidate_animated_layout(&self) {
        let cached = self
            .inner
            .measures
            .borrow()
            .iter()
            .filter(|slot| !slot.entries.is_empty())
            .count();
        let threshold = (cached / 4).max(1);
        let mut ids: Vec<ElementId> = Vec::new();
        let mut wholesale = false;
        {
            let anims = self.inner.live_anims.borrow();
            for (el, prop) in anims.keys() {
                if *prop != Prop::WIDTH.0 && *prop != Prop::HEIGHT.0 {
                    continue;
                }
                if ids.len() == threshold {
                    wholesale = true;
                    break;
                }
                ids.push(*el);
            }
        }
        if ids.is_empty() && !wholesale {
            return;
        }
        self.inner.layout_dirty.set(true);
        self.inner
            .layout_epoch
            .set(self.inner.layout_epoch.get().wrapping_add(1));
        if wholesale {
            clear_all_measures(&mut self.inner.measures.borrow_mut());
            let mut s = self.inner.stats.get();
            s.measure_invalidations += cached as u64;
            self.inner.stats.set(s);
            return;
        }
        ids.sort_unstable_by_key(|id| id.index);
        ids.dedup();
        let mut dropped = 0u32;
        for id in ids {
            dropped += self.drop_measure_chain(id);
        }
        if dropped > 0 {
            let mut s = self.inner.stats.get();
            s.measure_invalidations += u64::from(dropped);
            self.inner.stats.set(s);
        }
    }

    fn advance_clock(&self) {
        let mut c = self.inner.clock.get();
        c.advance();
        self.inner.clock.set(c);
        self.invalidate_animated_layout();
        self.mark_animated_damage();
    }

    /// Marks only the elements that are animating.
    ///
    /// An animation used to force a full repaint and throw away every cached
    /// layer. Its own box is the only thing that can change, and
    /// `bump_revision` touches the ancestor layers that contain it, so the rest
    /// of the scene stays cached (and scissored).
    fn mark_animated_damage(&self) {
        let ids: Vec<ElementId> = {
            let anims = self.inner.live_anims.borrow();
            let mut ids: Vec<ElementId> = anims.keys().map(|(el, _)| *el).collect();
            ids.sort_by_key(|id| id.index);
            ids.dedup();
            ids
        };
        for id in ids {
            self.mark_damage(id, Dirty::PAINT);
        }
    }

    pub fn live_f32(
        &self,
        el: ElementId,
        prop: Prop,
        target: f32,
        tween: Option<&AnimSpec>,
        spring: Option<&SpringSpec>,
    ) -> (f32, bool) {
        let key = (el, prop.0);
        if self.reduced_motion() || (tween.is_none() && spring.is_none()) {
            self.inner.live_anims.borrow_mut().remove(&key);
            return (target, false);
        }
        let now = self.now();
        let mut map = self.inner.live_anims.borrow_mut();
        let entry = map.entry(key).or_insert_with(|| {
            AnimState::F32(crate::live::F32State {
                current: target,
                from: target,
                start: now,
                last_target: target,
                tween: tween.copied(),
                spring: spring.copied(),
                velocity: 0.0,
                last_tick: now,
                initialized: false,
            })
        });

        if !matches!(entry, AnimState::F32(_)) {
            *entry = AnimState::F32(crate::live::F32State {
                current: target,
                from: target,
                start: now,
                last_target: target,
                tween: tween.copied(),
                spring: spring.copied(),
                velocity: 0.0,
                last_tick: now,
                initialized: false,
            });
        }
        let AnimState::F32(st) = entry else {
            return (target, false);
        };
        let (v, running) = AnimState::sample_f32(st, target, tween, spring, now);
        drop(map);
        if running {
            self.request_frame();
        }
        (v, running)
    }

    pub fn live_color(
        &self,
        el: ElementId,
        prop: Prop,
        target: sequoia_core::Color,
        tween: Option<&AnimSpec>,
    ) -> (sequoia_core::Color, bool) {
        let key = (el, prop.0);
        if self.reduced_motion() || tween.is_none() {
            self.inner.live_anims.borrow_mut().remove(&key);
            return (target, false);
        }
        let now = self.now();
        let mut map = self.inner.live_anims.borrow_mut();
        let entry = map.entry(key).or_insert_with(|| {
            AnimState::Color(crate::live::ColorState {
                current: target,
                from: target,
                start: now,
                last_target: target,
                tween: tween.copied(),
                smooth_rate: None,
                last_tick: now,
                initialized: false,
            })
        });
        if !matches!(entry, AnimState::Color(_)) {
            *entry = AnimState::Color(crate::live::ColorState {
                current: target,
                from: target,
                start: now,
                last_target: target,
                tween: tween.copied(),
                smooth_rate: None,
                last_tick: now,
                initialized: false,
            });
        }
        let AnimState::Color(st) = entry else {
            return (target, false);
        };
        let (v, running) = AnimState::sample_color(st, target, tween, None, now);
        drop(map);
        if running {
            self.request_frame();
        }
        (v, running)
    }

    pub fn live_color_exp(
        &self,
        el: ElementId,
        prop: Prop,
        target: sequoia_core::Color,
        rate: f32,
    ) -> (sequoia_core::Color, bool) {
        let key = (el, prop.0);
        if self.reduced_motion() || !(rate > 0.0) {
            self.inner.live_anims.borrow_mut().remove(&key);
            return (target, false);
        }
        let now = self.now();
        let mut map = self.inner.live_anims.borrow_mut();
        let entry = map.entry(key).or_insert_with(|| {
            AnimState::Color(crate::live::ColorState {
                current: target,
                from: target,
                start: now,
                last_target: target,
                tween: None,
                smooth_rate: Some(rate),
                last_tick: now,
                initialized: false,
            })
        });
        if !matches!(entry, AnimState::Color(_)) {
            *entry = AnimState::Color(crate::live::ColorState {
                current: target,
                from: target,
                start: now,
                last_target: target,
                tween: None,
                smooth_rate: Some(rate),
                last_tick: now,
                initialized: false,
            });
        }
        let AnimState::Color(st) = entry else {
            return (target, false);
        };
        let (v, running) = AnimState::sample_color(st, target, None, Some(rate), now);
        drop(map);
        if running {
            self.request_frame();
        }
        (v, running)
    }

    pub fn live_vec2(
        &self,
        el: ElementId,
        prop: Prop,
        target: sequoia_core::Vec2,
        tween: Option<&AnimSpec>,
        spring: Option<&SpringSpec>,
    ) -> (sequoia_core::Vec2, bool) {
        let key = (el, prop.0);
        if self.reduced_motion() || (tween.is_none() && spring.is_none()) {
            self.inner.live_anims.borrow_mut().remove(&key);
            return (target, false);
        }
        let now = self.now();
        let mut map = self.inner.live_anims.borrow_mut();
        let entry = map.entry(key).or_insert_with(|| {
            AnimState::Vec2(crate::live::Vec2State {
                current: target,
                from: target,
                start: now,
                last_target: target,
                tween: tween.copied(),
                spring: spring.copied(),
                velocity: sequoia_core::Vec2::ZERO,
                last_tick: now,
                initialized: false,
            })
        });
        if !matches!(entry, AnimState::Vec2(_)) {
            *entry = AnimState::Vec2(crate::live::Vec2State {
                current: target,
                from: target,
                start: now,
                last_target: target,
                tween: tween.copied(),
                spring: spring.copied(),
                velocity: sequoia_core::Vec2::ZERO,
                last_tick: now,
                initialized: false,
            });
        }
        let AnimState::Vec2(st) = entry else {
            return (target, false);
        };
        let (v, running) = AnimState::sample_vec2(st, target, tween, spring, now);
        drop(map);
        if running {
            self.request_frame();
        }
        (v, running)
    }

    pub fn resolve_live_f32(&self, el: ElementId, prop: Prop, live: &Live<f32>) -> f32 {
        let target = live.target_untracked();
        let (v, _) = self.live_f32(
            el,
            prop,
            target,
            live.tween_spec().as_ref(),
            live.spring_spec().as_ref(),
        );
        v
    }

    pub fn resolve_live_vec2(
        &self,
        el: ElementId,
        prop: Prop,
        live: &Live<sequoia_core::Vec2>,
    ) -> sequoia_core::Vec2 {
        let target = live.target_untracked();
        let (v, _) = self.live_vec2(
            el,
            prop,
            target,
            live.tween_spec().as_ref(),
            live.spring_spec().as_ref(),
        );
        v
    }

    pub fn live_anim_count(&self) -> usize {
        self.inner.live_anims.borrow().len()
    }

    pub fn shapes(&self) -> &sequoia_draw::ShapeCache {
        &self.inner.shapes
    }

    pub fn mount(&self, root: impl View + 'static) {
        self.mount_any(AnyView::new(root));
    }

    pub fn mount_any(&self, root: AnyView) {
        if let Some(old) = self.inner.root.get() {
            self.unmount_subtree(old);
        }
        let value = unwrap_any(root.into_inner());
        let id = self.alloc(value, None, 0, 0);
        if let Some(v) = self.view_rc(id) {
            self.build_with(id, v);
        }
        if let Some(v) = self.view_rc(id) {
            let type_name = v.type_name().to_string();
            if std::panic::catch_unwind(AssertUnwindSafe(|| {
                v.on_mount();
            }))
            .is_err()
            {
                self.record_error(id, type_name, "on_mount panicked".to_string());
            }
        }
        self.apply_autofocus(id);
        self.inner.root.set(Some(id));
        self.mark_full_damage();
    }

    pub fn with_state<S: Default + 'static, R>(
        &self,
        el: ElementId,
        f: impl FnOnce(&mut S) -> R,
    ) -> R {
        struct Reinsert<'a> {
            map: &'a RefCell<HashMap<ElementId, Box<dyn Any>>>,
            el: ElementId,
            slot: Option<Box<dyn Any>>,
        }
        impl Drop for Reinsert<'_> {
            fn drop(&mut self) {
                if let Some(slot) = self.slot.take() {
                    self.map.borrow_mut().insert(self.el, slot);
                }
            }
        }

        let slot = match self.inner.states.borrow_mut().remove(&el) {
            Some(b) if b.is::<S>() => b,

            Some(_) | None => Box::new(S::default()),
        };
        let mut guard = Reinsert {
            map: &self.inner.states,
            el,
            slot: Some(slot),
        };
        let s = guard
            .slot
            .as_mut()
            .and_then(|b| b.downcast_mut::<S>())
            .expect("slot has type S after checking is::<S>()");
        f(s)
    }

    pub fn read_state<S: Default + 'static, R>(&self, el: ElementId, f: impl FnOnce(&S) -> R) -> R {
        self.with_state::<S, R>(el, |s| f(s))
    }

    pub fn state_count(&self) -> usize {
        self.inner.states.borrow().len()
    }

    pub fn has_state(&self, el: ElementId) -> bool {
        self.inner.states.borrow().contains_key(&el)
    }

    pub fn track_scoped(&self, el: ElementId, cancel: impl FnOnce() + 'static) {
        if !self.is_alive(el) {
            cancel();
            return;
        }
        self.inner
            .scoped_cancels
            .borrow_mut()
            .entry(el)
            .or_default()
            .push(Box::new(cancel));
    }

    pub fn scoped_count(&self) -> usize {
        self.inner
            .scoped_cancels
            .borrow()
            .values()
            .map(|v| v.len())
            .sum()
    }

    pub fn request_rebuild(&self, el: ElementId) {
        self.inner.schedule(el);
    }

    pub fn tick(&self) {
        self.advance_clock();
        self.settle();
    }

    fn settle(&self) {
        flush_effects();
        loop {
            let next = self.inner.queue.borrow_mut().pop();
            let Some(id) = next else { break };
            let flags = {
                self.inner
                    .arena
                    .borrow()
                    .get(id)
                    .map(|e| e.dirty)
                    .unwrap_or_else(Dirty::empty)
            };
            if flags.is_empty() {
                continue;
            }
            if self.rebuild_can_wait(id) {
                // Leave the flags set: the next layout that reaches this
                // element rebuilds it in `measure_inner`. Keeping it out of
                // the queue stops `has_pending_layout` from re-running the
                // whole layout for content no one can see.
                continue;
            }
            if let Some(e) = self.inner.arena.borrow_mut().get_mut(id) {
                e.dirty = Dirty::empty();
            }
            if !flags.needs_layout() {
                continue;
            }
            let Some(v) = self.view_rc(id) else { continue };
            self.build_with(id, v);
            self.mark_damage(id, Dirty::PAINT);
            let mut s = self.inner.stats.get();
            s.rebuilds += 1;
            self.inner.stats.set(s);
        }
    }

    /// Whether a rebuild can wait until layout reaches the element.
    ///
    /// Only leaves fully outside the viewport qualify: their content is not
    /// painted, and their rect will be recomputed when they scroll in.
    fn rebuild_can_wait(&self, id: ElementId) -> bool {
        let viewport = self.inner.viewport.get();
        if viewport.is_empty() {
            return false;
        }
        let arena = self.inner.arena.borrow();
        arena
            .get(id)
            .is_some_and(|e| Self::element_can_wait(e, viewport))
    }

    /// Whether a leaf can keep its dirty flags until layout reaches it.
    ///
    /// Parked rows sit far off screen; other rows are off screen when their
    /// last arranged rect no longer overlaps the viewport.
    fn element_can_wait(e: &Element, viewport: Rect) -> bool {
        let rect = e.rect.get();
        let parked = rect.right() < viewport.left() || rect.bottom() < viewport.top();
        let offscreen = !rect.is_empty() && !rect.intersects(viewport);
        (parked || offscreen) && e.view.as_ref().is_some_and(|v| v.is_leaf())
    }

    #[must_use]
    pub fn root(&self) -> Option<ElementId> {
        self.inner.root.get()
    }

    pub fn is_alive(&self, id: ElementId) -> bool {
        // Query APIs use `try_borrow`: they are called from user callbacks
        // while the runtime may hold the arena borrowed (see module docs).
        let Ok(arena) = self.inner.arena.try_borrow() else {
            return false;
        };
        arena.get(id).is_some()
    }

    pub fn children(&self, id: ElementId) -> Vec<ElementId> {
        let Ok(arena) = self.inner.arena.try_borrow() else {
            return Vec::new();
        };
        arena
            .get(id)
            .map(|e| e.children.clone())
            .unwrap_or_default()
    }

    pub fn children_len(&self, id: ElementId) -> usize {
        let Ok(arena) = self.inner.arena.try_borrow() else {
            return 0;
        };
        arena.get(id).map(|e| e.children.len()).unwrap_or(0)
    }

    /// Returns one child without cloning the parent's child list.
    ///
    /// Hit-testing and painting walk children on every frame; cloning the Vec
    /// per node made those paths allocate once per visited element.
    pub fn child_at(&self, id: ElementId, index: usize) -> Option<ElementId> {
        let Ok(arena) = self.inner.arena.try_borrow() else {
            return None;
        };
        arena.get(id)?.children.get(index).copied()
    }

    pub fn key_of(&self, id: ElementId) -> Option<u64> {
        let Ok(arena) = self.inner.arena.try_borrow() else {
            return None;
        };
        arena.get(id).map(|e| e.key)
    }

    pub fn rect_of(&self, id: ElementId) -> Option<Rect> {
        let Ok(arena) = self.inner.arena.try_borrow() else {
            return None;
        };
        arena.get(id).map(|e| e.rect.get())
    }
    pub fn find_by_test_id(&self, test_id: &str) -> Option<ElementId> {
        let Ok(arena) = self.inner.arena.try_borrow() else {
            return None;
        };
        for (i, slot) in arena.slots.iter().enumerate() {
            let Some(el) = slot else { continue };
            let id = ElementId {
                index: i as u32,
                generation: arena.generations[i],
            };
            if arena.get(id).is_none() {
                continue;
            }
            let Some(view) = el.view.clone() else {
                continue;
            };
            if view.test_id_erased().as_deref() == Some(test_id) {
                return Some(id);
            }
        }
        None
    }

    pub fn element_count(&self) -> usize {
        self.inner
            .arena
            .try_borrow()
            .map(|arena| arena.alive())
            .unwrap_or(0)
    }

    pub fn stats(&self) -> Stats {
        self.inner.stats.get()
    }

    /// Returns `(measure calls, cache hits)` since the last reset.
    ///
    /// A healthy incremental layout keeps calls close to hits: a cache miss
    /// means the element was measured (and text shaped) again.
    pub fn measure_cache_stats(&self) -> (u64, u64) {
        (
            self.inner.measure_calls.get(),
            self.inner.measure_hits.get(),
        )
    }

    /// Clears the [`Runtime::measure_cache_stats`] counters.
    pub fn reset_measure_cache_stats(&self) {
        self.inner.measure_calls.set(0);
        self.inner.measure_hits.set(0);
        self.inner.measure_ns.set(0);
        self.inner.arrange_ns.set(0);
    }

    /// Returns `(measure, arrange)` duration in nanoseconds for the last layout.
    pub fn layout_breakdown(&self) -> (u64, u64) {
        (self.inner.measure_ns.get(), self.inner.arrange_ns.get())
    }

    pub fn errors(&self) -> Vec<RuntimeError> {
        self.inner
            .errors
            .try_borrow()
            .map(|errors| errors.clone())
            .unwrap_or_default()
    }

    pub fn errors_seq(&self) -> Signal<u64> {
        self.inner.errors_seq.clone()
    }

    pub fn clear_errors(&self) {
        self.inner.errors.borrow_mut().clear();
    }

    pub fn is_descendant_of(&self, el: ElementId, ancestor: ElementId) -> bool {
        let mut cur = Some(el);
        while let Some(e) = cur {
            if e == ancestor {
                return true;
            }
            cur = self.parent_of(e);
        }
        false
    }

    fn record_error(&self, element: ElementId, type_name: String, message: String) {
        let err = RuntimeError {
            element,
            type_name,
            message,
        };
        {
            let mut errors = self.inner.errors.borrow_mut();
            if errors.len() >= MAX_ERRORS {
                errors.remove(0);
            }
            errors.push(err.clone());
        }
        let mut s = self.inner.stats.get();
        s.errors += 1;
        self.inner.stats.set(s);
        self.inner.errors_seq.update(|n| *n += 1);
        self.notify_boundaries(element, &err);
    }

    fn notify_boundaries(&self, element: ElementId, err: &RuntimeError) {
        let chain: Vec<ElementId> = {
            let Ok(arena) = self.inner.arena.try_borrow() else {
                return;
            };
            let mut out = Vec::new();
            let mut cur = arena.get(element).and_then(|_| self.parent_of(element));
            while let Some(id) = cur {
                out.push(id);
                cur = arena.get(id).and_then(|e| e.parent);
            }
            out
        };
        for id in chain {
            if let Some(boundary) = self.view::<crate::error_boundary::ErrorBoundary>(id) {
                boundary.notify(self, id, err);
                return;
            }
        }
    }

    pub fn interact(&self) -> InteractState {
        self.inner.interact.get()
    }

    pub fn pointer_pos(&self) -> Option<Point> {
        let st = self.inner.interact.get();
        st.pointer_seen.then_some(st.cursor)
    }

    fn subtree_wants_hover(&self, mut el: Option<ElementId>) -> bool {
        while let Some(e) = el {
            if self
                .view_rc(e)
                .map(|v| v.wants_hover_updates_erased())
                .unwrap_or(false)
            {
                return true;
            }
            el = self.parent_of(e);
        }
        false
    }

    pub fn cursor_icon(&self) -> CursorIcon {
        if self.inner.active_drag.borrow().is_some() {
            return CursorIcon::Grabbing;
        }
        let st = self.inner.interact.get();
        let mut cur = st.captured.or(st.hovered);
        while let Some(id) = cur {
            let Some(v) = self.view_rc(id) else {
                break;
            };
            let (state, _) = self.view_state(id);
            let icon = v.cursor_icon_erased(state);
            if icon != CursorIcon::Default {
                return icon;
            }
            cur = self.parent_of(id);
        }
        CursorIcon::Default
    }

    pub fn type_name_of(&self, id: ElementId) -> Option<String> {
        self.inner
            .arena
            .borrow()
            .get(id)?
            .view
            .as_ref()
            .map(|v| v.type_name().to_string())
    }

    pub fn view<T: View + 'static>(&self, id: ElementId) -> Option<Rc<T>> {
        let rc = self.view_rc(id)?;
        let any: Rc<dyn Any> = rc.as_any_rc();
        any.downcast::<T>().ok()
    }

    /// Whether the next [`Runtime::layout`] call has work to do.
    ///
    /// True for structural rebuilds and pending layout marks.
    /// Paint-only damage leaves the layout clean.
    pub fn layout_dirty(&self) -> bool {
        self.inner.layout_dirty.get() || self.has_pending_layout()
    }

    pub(crate) fn invalidate_layout(&self) {
        self.inner.layout_dirty.set(true);
    }

    /// Solves layout for `bounds`.
    ///
    /// The pass is skipped when the viewport and [`Runtime::layout_dirty`] are
    /// clean. Structural changes, scroll offsets, layout animations, and new
    /// viewports mark layout dirty.
    pub fn layout(&self, bounds: Rect, text: &mut TextSystem) {
        const MAX_SETTLE_PASSES: u8 = 4;
        if self.inner.viewport.get() == bounds
            && !self.inner.layout_dirty.get()
            && !self.has_pending_layout()
        {
            return;
        }
        // Apply reactive and structural updates before measuring. Otherwise
        // the queue is still full when the first pass ends, `has_pending_layout`
        // forces another pass, and the whole tree is laid out again after the
        // rebuild. Settling first gives one rebuild plus one layout pass.
        self.settle();
        for pass in 0..MAX_SETTLE_PASSES {
            self.inner.layout_dirty.set(false);
            self.layout_once(bounds, text);
            if !self.has_pending_layout() {
                // Rebuilding a deferred off-screen leaf during measure sets
                // this flag; the pass that just finished incorporated it.
                self.inner.layout_dirty.set(false);
                return;
            }
            if pass + 1 < MAX_SETTLE_PASSES {
                self.settle();
            }
        }
        log::warn!(
            "sequoia-view: layout still dirty after {MAX_SETTLE_PASSES} passes; \
             a view is scheduling layout while being laid out"
        );
    }

    fn has_pending_layout(&self) -> bool {
        let queue = self.inner.queue.borrow();
        if queue.is_empty() {
            return false;
        }
        let viewport = self.inner.viewport.get();
        let arena = self.inner.arena.borrow();
        queue.iter().any(|id| {
            let Some(e) = arena.get(*id) else {
                return false;
            };
            // An off-screen leaf that `settle` deferred is not a reason to run
            // another full layout pass: layout only reaches it once it is
            // visible, and `measure_inner` rebuilds it then.
            e.dirty.needs_layout() && (viewport.is_empty() || !Self::element_can_wait(e, viewport))
        })
    }

    fn layout_once(&self, bounds: Rect, text: &mut TextSystem) {
        let Some(root) = self.inner.root.get() else {
            return;
        };
        // One pass number stamps both the wrap cache and the measure→arrange
        // scratch, replacing the per-pass `wrap_cache.clear()`.
        let pass = self.inner.layout_pass.get().wrapping_add(1);
        self.inner.layout_pass.set(if pass == 0 { 1 } else { pass });
        if self.inner.viewport.get() != bounds {
            self.inner.layers.borrow_mut().invalidate_all();
            let mut damage = self.inner.damage.borrow_mut();
            damage.mark_full();
            damage.mark_layout();
        }
        self.inner.viewport.set(bounds);

        self.inner.window_size.set(bounds.size);
        let default_font_size = self
            .inner
            .environment
            .borrow()
            .get::<Theme>()
            .unwrap_or_else(Theme::dark)
            .font_size;
        let mut ctx = LayoutCtx::new(text, default_font_size);
        let c = Constraints::loose(Size::new(bounds.size.width, bounds.size.height));
        let measure_start = Instant::now();
        // The root call has no ancestor `measure` to catch a panicking
        // cache probe (see `measure`), so guard it here once per pass.
        let measured =
            match std::panic::catch_unwind(AssertUnwindSafe(|| self.measure(root, c, &mut ctx))) {
                Ok(s) => s,
                Err(_) => {
                    let type_name = self.type_name_of(root).unwrap_or_else(|| "?".into());
                    self.record_error(root, type_name, "measure panicked".to_string());
                    Size::ZERO
                }
            };
        self.inner
            .measure_ns
            .set(measure_start.elapsed().as_nanos() as u64);
        let root_size = if self.inner.root_fill.get() {
            filled_root_size(self.child_layout_style(root), bounds.size, measured)
        } else {
            measured
        };
        self.warn_if_root_not_fill(root, bounds, root_size);
        let root_rect = Rect::new(bounds.origin, root_size);
        let arrange_start = Instant::now();
        self.arrange(root, root_rect, &mut ctx);
        self.inner
            .arrange_ns
            .set(arrange_start.elapsed().as_nanos() as u64);

        self.layout_overlays(bounds, &mut ctx);
    }

    pub fn paint(&self, list: &mut RenderList, text: &mut TextSystem) {
        self.paint_region(list, text, CullCtx::ENABLED);
    }

    /// Paint with recoverable culling driven by `cull`.
    ///
    /// `paint` keeps the enabled culling path that this runtime used before
    /// the damage work, so existing benchmarks and callers do not pay for
    /// off-screen shaping. `CullCtx::DISABLED` is available for callers that
    /// need a full CPU pass; RenderList still drops items fully outside the
    /// active clip at push time, so the visible output is the same.
    pub fn paint_region(&self, list: &mut RenderList, text: &mut TextSystem, cull: CullCtx) {
        self.inner.redraw_armed.set(false);
        // Transient overlays live for exactly one frame. Collect them before
        // painting and remove them afterwards: hiding them up front meant an
        // overlay created by an event was gone before it could be drawn.
        let doomed = self.inner.overlays.borrow().transient_ids();
        // Paint once into a scratch list while the shape cache records misses
        // instead of tessellating them, then build the recorded set on worker
        // threads before the real pass. If nothing was missing the scratch
        // list already is the frame, so warm frames still paint only once.
        // `paint_self` therefore has to stay free of accumulated state, which
        // the glyph-atlas repaint loop already requires.
        let session = RefCell::new(PaintSession::default());
        let mut scratch = RenderList::new();
        self.inner.shapes.begin_prefetch();
        self.paint_pass(&mut scratch, text, cull, &session);
        let misses = self.inner.shapes.end_prefetch();
        if misses == 0 {
            self.commit_paint_session(session.into_inner());
            if list.is_empty() {
                *list = scratch;
            } else {
                list.append(&scratch);
            }
            self.hide_transient_overlays(doomed);
            return;
        }
        // The prefetch pass painted placeholder shapes, so drop everything it
        // would have cached and paint again with the shapes now available.
        session.replace(PaintSession::default());
        self.inner.shapes.tessellate_prefetch();
        self.paint_pass(list, text, cull, &session);
        self.commit_paint_session(session.into_inner());
        self.hide_transient_overlays(doomed);
    }

    fn hide_transient_overlays(&self, ids: Vec<OverlayId>) {
        for id in ids {
            self.dismiss_overlay(id);
        }
    }

    fn commit_paint_session(&self, session: PaintSession) {
        self.inner
            .layer_hits
            .set(self.inner.layer_hits.get().wrapping_add(session.layer_hits));
        self.inner.layer_misses.set(
            self.inner
                .layer_misses
                .get()
                .wrapping_add(session.layer_misses),
        );
        if session.captures.is_empty() {
            return;
        }
        let mut layers = self.inner.layers.borrow_mut();
        for (key, stamp, captured) in session.captures {
            layers.invalidate_element(key.element_id);
            layers.insert_stamped(key, captured, stamp);
        }
    }

    fn paint_pass(
        &self,
        list: &mut RenderList,
        text: &mut TextSystem,
        cull: CullCtx,
        session: &RefCell<PaintSession>,
    ) {
        self.inner.surfaces.borrow_mut().clear();

        let Some(root) = self.inner.root.get() else {
            return;
        };
        let env = self.inner.environment.borrow().clone();
        let hover_chain = self.hover_chain();
        let pass = PaintPass {
            env: &env,
            hover_chain: &hover_chain,
            session,
        };
        // Nothing outside the viewport can reach the image, so clip the root
        // paint to it. Without this, an unbounded subtree (for example a
        // scroll view whose height follows its content) keeps shaping text and
        // pushing quads for thousands of rows that are never shown.
        let viewport = self.inner.viewport.get();
        let root_clip = cull.is_enabled() && !viewport.is_empty();
        if root_clip {
            list.push_clip(viewport);
        }
        self.paint_rec(
            root,
            Vec2::ZERO,
            1.0,
            Transform::IDENTITY,
            list,
            text,
            cull,
            pass,
            0,
        );

        {
            let viewport = self.inner.viewport.get();
            let default_font_size = self
                .inner
                .environment
                .borrow()
                .get::<Theme>()
                .unwrap_or_else(Theme::dark)
                .font_size;
            let mut ctx = LayoutCtx::new(&mut *text, default_font_size);
            self.layout_overlays(viewport, &mut ctx);
        }

        let ids = self.inner.overlays.borrow().ordered_ids();
        for id in ids {
            let el = self
                .inner
                .overlays
                .borrow()
                .get(id)
                .and_then(|e| e.element.get());
            if let Some(el) = el {
                self.paint_rec(
                    el,
                    Vec2::ZERO,
                    1.0,
                    Transform::IDENTITY,
                    list,
                    text,
                    cull,
                    pass,
                    0,
                );
            }
        }
        if root_clip {
            list.pop_clip();
        }

        self.inner
            .live_anims
            .borrow_mut()
            .retain(|(el, _), _| self.inner.arena.borrow().get(*el).is_some());
    }

    pub fn take_surface_draws(&self) -> Vec<SurfaceDraw> {
        std::mem::take(&mut *self.inner.surfaces.borrow_mut())
    }

    pub fn hit_test(&self, pos: Point) -> Option<ElementId> {
        if let Some(hit) = self.hit_overlays(pos) {
            return Some(hit);
        }

        let root = self.inner.root.get()?;
        self.hit_rec(root, pos)
    }

    fn hit_rec(&self, el: ElementId, pos: Point) -> Option<ElementId> {
        self.hit_rec_depth(el, pos, 0)
    }

    fn hit_rec_depth(&self, el: ElementId, pos: Point, depth: usize) -> Option<ElementId> {
        if depth > MAX_TREE_WALK_DEPTH {
            log::warn!(
                "sequoia-view: hit-test deeper than {MAX_TREE_WALK_DEPTH} levels — skipping subtree"
            );
            return None;
        }
        let rect = {
            let arena = self.inner.arena.borrow();
            arena.get(el)?.rect.get()
        };
        if !rect.contains(pos) {
            return None;
        }
        let v = self.view_rc(el);
        if v.as_ref()
            .is_some_and(|v| !v.layout_style_erased().hit_testable_subtree)
        {
            return None;
        }
        let self_only = v.as_ref().is_some_and(|v| v.hit_test_self_only_erased());
        let self_hit = v
            .as_ref()
            .is_some_and(|v| v.hit_test_self_erased(pos, rect));
        if self_only && self_hit {
            return Some(el);
        }
        for i in (0..self.children_len(el)).rev() {
            if let Some(c) = self.child_at(el, i)
                && let Some(h) = self.hit_rec_depth(c, pos, depth + 1)
            {
                return Some(h);
            }
        }
        let hitable = v.as_ref().map(|v| v.hit_testable_erased()).unwrap_or(true);
        if !hitable {
            return None;
        }
        if self_only {
            return None;
        }
        if self_hit {
            return Some(el);
        }
        Some(el)
    }
    /// Moves the pointer without keyboard modifiers.
    ///
    /// Prefer [`Runtime::pointer_move_with_mods`] on platforms that track
    /// modifier state.
    pub fn pointer_move(&self, pos: Point, text: &mut TextSystem) {
        self.pointer_move_with_mods(pos, Modifiers::NONE, text);
    }

    /// Moves the pointer and reports the current keyboard modifiers on the
    /// resulting [`PointerEvent::Move`].
    pub fn pointer_move_with_mods(&self, pos: Point, modifiers: Modifiers, text: &mut TextSystem) {
        let mut st = self.inner.interact.get();
        st.cursor = pos;
        st.pointer_seen = true;
        let old_hover = st.hovered;
        if st.captured.is_none() {
            st.hovered = self.hit_test(pos);
            self.inner.interact.set(st);
        }
        if old_hover != st.hovered {
            for el in [old_hover, st.hovered].iter().flatten() {
                self.inner.mark(*el, Dirty::PAINT);
            }
            self.request_redraw();
        }

        if self.subtree_wants_hover(st.hovered) {
            self.request_redraw();
        }

        if self.inner.pending_drag.borrow().is_some() || self.inner.active_drag.borrow().is_some() {
            self.poll_pending(pos, modifiers, text);
        }
        let ev = Event::Pointer(PointerEvent::Move { pos, modifiers });
        match st.captured {
            Some(c) => {
                let _ = self.dispatch_single(c, &ev, pos, text);
            }
            None => {
                if let Some(t) = st.hovered {
                    let _ = self.dispatch_single(t, &ev, pos, text);
                }
            }
        }
        if let Event::Pointer(pe) = &ev {
            match st.captured {
                Some(c) => self.forward_surface_pointer(c, pe),
                None => {
                    if let Some(t) = st.hovered {
                        self.forward_surface_pointer(t, pe);
                    }
                }
            }
        }
    }

    fn forward_surface_pointer(&self, el: ElementId, event: &PointerEvent) {
        let Some(v) = self.view_rc(el) else { return };
        let Some(mut binding) = v.surface_input_erased() else {
            return;
        };
        let Some(rect) = self.rect_of(el) else { return };
        (binding.on_pointer)(event, rect);
    }

    fn forward_surface_key(&self, el: ElementId, event: &KeyEvent) {
        let Some(v) = self.view_rc(el) else { return };
        let Some(mut binding) = v.surface_input_erased() else {
            return;
        };
        (binding.on_key)(event);
    }

    fn forward_surface_key_up(&self, el: ElementId, event: &KeyEvent) {
        let Some(v) = self.view_rc(el) else { return };
        let Some(mut binding) = v.surface_input_erased() else {
            return;
        };
        if let Some(handler) = binding.on_key_up.as_mut() {
            handler(event);
        }
    }

    pub fn pointer_down(
        &self,
        pos: Point,
        button: PointerButton,
        mods: Modifiers,
        text: &mut TextSystem,
    ) {
        if button != PointerButton::Left && self.inner.active_drag.borrow().is_some() {
            self.cancel_drag(text);
            return;
        }

        // Double-click synthesis: a press close in time and space to
        // the previous press of the same button increments the count.
        let click_count = {
            let now = Instant::now();
            let count = match self.inner.last_click.get() {
                Some((b, p, t, c))
                    if b == button
                        && (pos - p).length() <= DOUBLE_CLICK_MAX_DISTANCE
                        && now.duration_since(t)
                            <= Duration::from_millis(DOUBLE_CLICK_MAX_INTERVAL_MS) =>
                {
                    c + 1
                }
                _ => 1,
            };
            self.inner.last_click.set(Some((button, pos, now, count)));
            count
        };

        let doomed = self.inner.overlays.borrow().outside_dismiss_ids(pos);
        for id in doomed {
            self.dismiss_overlay(id);
        }
        let target = self.hit_test(pos);
        {
            let mut st = self.inner.interact.get();
            st.cursor = pos;
            st.pressed = target;

            st.focus = match target {
                None => None,
                Some(t) => self.nearest_focusable(t).or(st.focus),
            };

            if st.focus.is_some_and(|f| !self.is_alive(f)) {
                st.focus = None;
            }
            self.inner.interact.set(st);
        }
        self.dismiss_focus_lost(target);
        if let Some(t) = target {
            let ev = Event::Pointer(PointerEvent::Down {
                button,
                pos,
                modifiers: mods,
            });
            self.dispatch_chain(t, &ev, pos, text);
            if let Event::Pointer(pe) = &ev {
                self.forward_surface_pointer(t, pe);
            }
            if let Some(cap) = self.auto_capture(t) {
                let mut st = self.inner.interact.get();
                st.captured = Some(cap);
                self.inner.interact.set(st);
            }
        }
        if click_count >= 2
            && let Some(t) = target
        {
            let ev = Event::Pointer(PointerEvent::DoubleClick {
                button,
                pos,
                modifiers: mods,
                count: click_count,
            });
            self.dispatch_chain(t, &ev, pos, text);
            if let Event::Pointer(pe) = &ev {
                self.forward_surface_pointer(t, pe);
            }
        }
        self.request_redraw();
    }

    pub fn pointer_up(
        &self,
        pos: Point,
        button: PointerButton,
        mods: Modifiers,
        text: &mut TextSystem,
    ) {
        if self.inner.active_drag.borrow().is_some() {
            if button == PointerButton::Left {
                self.finish_drop(pos, mods, text);
            } else {
                self.cancel_drag(text);
            }
            return;
        }

        if self.inner.pending_drag.borrow().is_some() {
            self.inner.pending_drag.borrow_mut().take();
            let mut st = self.inner.interact.get();
            st.captured = None;
            self.inner.interact.set(st);
        }
        let mut st = self.inner.interact.get();
        st.cursor = pos;
        st.hovered = self.hit_test(pos);
        self.inner.interact.set(st);
        let ev = Event::Pointer(PointerEvent::Up {
            button,
            pos,
            modifiers: mods,
        });
        match st.captured {
            Some(c) => {
                let handled = self.dispatch_single(c, &ev, pos, text);

                if !handled
                    && let Some(p) = st.pressed
                    && p != c
                    && self.is_alive(p)
                {
                    self.dispatch_chain(p, &ev, pos, text);
                }
            }
            None => {
                if let Some(p) = st.pressed {
                    self.dispatch_chain(p, &ev, pos, text);
                }
            }
        }
        if let Event::Pointer(pe) = &ev {
            match st.captured {
                Some(c) => self.forward_surface_pointer(c, pe),
                None => {
                    if let Some(p) = st.pressed {
                        self.forward_surface_pointer(p, pe);
                    }
                }
            }
        }
        let mut st2 = self.inner.interact.get();
        st2.pressed = None;
        st2.captured = None;
        self.inner.interact.set(st2);
        self.request_redraw();
    }

    pub fn wheel(&self, pos: Point, delta: Vec2, modifiers: Modifiers, text: &mut TextSystem) {
        let Some(target) = self.hit_test(pos) else {
            return;
        };
        let ev = Event::Pointer(PointerEvent::Wheel {
            delta,
            pos,
            modifiers,
        });
        self.dispatch_chain(target, &ev, pos, text);
        if let Event::Pointer(pe) = &ev {
            self.forward_surface_pointer(target, pe);
        }
        self.request_redraw();
    }

    pub fn pointer_pressure(&self) -> f32 {
        self.inner.stylus_pressure.get()
    }

    pub fn pointer_tool(&self) -> PenTool {
        self.inner.stylus_tool.get()
    }

    pub fn active_touches(&self) -> Vec<(u64, Point)> {
        self.inner
            .touches
            .borrow()
            .iter()
            .map(|(k, v)| (*k, *v))
            .collect()
    }

    fn set_stylus(&self, pressure: f32, tool: PenTool) {
        self.inner.stylus_pressure.set(pressure.clamp(0.0, 1.0));
        self.inner.stylus_tool.set(tool);
    }

    pub fn pen_down(
        &self,
        pos: Point,
        button: PointerButton,
        pressure: f32,
        tilt: Vec2,
        tool: PenTool,
        mods: Modifiers,
        text: &mut TextSystem,
    ) {
        let _ = tilt;
        self.set_stylus(pressure, tool);
        self.pointer_down(pos, button, mods, text);
    }

    pub fn pen_move(
        &self,
        pos: Point,
        pressure: f32,
        tilt: Vec2,
        tool: PenTool,
        text: &mut TextSystem,
    ) {
        let _ = tilt;
        self.set_stylus(pressure, tool);
        self.pointer_move(pos, text);
    }

    pub fn pen_up(
        &self,
        pos: Point,
        button: PointerButton,
        pressure: f32,
        mods: Modifiers,
        text: &mut TextSystem,
    ) {
        self.set_stylus(pressure, self.inner.stylus_tool.get());
        self.pointer_up(pos, button, mods, text);
    }

    pub fn touch_down(
        &self,
        id: u64,
        pos: Point,
        force: Option<f32>,
        mods: Modifiers,
        text: &mut TextSystem,
    ) {
        let first = self.inner.touches.borrow().is_empty();
        self.inner.touches.borrow_mut().insert(id, pos);
        self.set_stylus(force.unwrap_or(1.0), PenTool::Touch);
        if first {
            self.pointer_down(pos, PointerButton::Left, mods, text);
        }
        if let Some(t) = self.hit_test(pos) {
            let ev = Event::Pointer(PointerEvent::TouchDown {
                id,
                pos,
                force,
                modifiers: mods,
            });
            self.dispatch_chain(t, &ev, pos, text);
            if let Event::Pointer(pe) = &ev {
                self.forward_surface_pointer(t, pe);
            }
        }
        self.request_redraw();
    }

    pub fn touch_move(&self, id: u64, pos: Point, force: Option<f32>, text: &mut TextSystem) {
        let is_first = self
            .inner
            .touches
            .borrow()
            .keys()
            .next()
            .is_some_and(|first| *first == id);
        self.inner.touches.borrow_mut().insert(id, pos);
        self.set_stylus(force.unwrap_or(1.0), PenTool::Touch);
        if is_first {
            self.pointer_move(pos, text);
        }
        let ev = Event::Pointer(PointerEvent::TouchMove {
            id,
            pos,
            force,
            modifiers: Modifiers::NONE,
        });

        match self.inner.interact.get().captured {
            Some(c) => {
                self.dispatch_single(c, &ev, pos, text);
                if let Event::Pointer(pe) = &ev {
                    self.forward_surface_pointer(c, pe);
                }
            }
            None => {
                if let Some(t) = self.hit_test(pos) {
                    self.dispatch_chain(t, &ev, pos, text);
                    if let Event::Pointer(pe) = &ev {
                        self.forward_surface_pointer(t, pe);
                    }
                }
            }
        }
        self.request_redraw();
    }

    pub fn touch_up(&self, id: u64, pos: Point, mods: Modifiers, text: &mut TextSystem) {
        let was_last = {
            let mut touches = self.inner.touches.borrow_mut();
            touches.remove(&id);
            touches.is_empty()
        };
        let ev = Event::Pointer(PointerEvent::TouchUp {
            id,
            pos,
            modifiers: mods,
        });

        match self.inner.interact.get().captured {
            Some(c) => {
                self.dispatch_single(c, &ev, pos, text);
                if let Event::Pointer(pe) = &ev {
                    self.forward_surface_pointer(c, pe);
                }
            }
            None => {
                if let Some(t) = self.hit_test(pos) {
                    self.dispatch_chain(t, &ev, pos, text);
                    if let Event::Pointer(pe) = &ev {
                        self.forward_surface_pointer(t, pe);
                    }
                }
            }
        }
        if was_last {
            self.pointer_up(pos, PointerButton::Left, mods, text);
        } else {
            self.request_redraw();
        }
    }

    pub fn pinch(&self, pos: Point, delta: f32, mods: Modifiers, text: &mut TextSystem) {
        let Some(target) = self.hit_test(pos) else {
            return;
        };
        let ev = Event::Pointer(PointerEvent::Pinch {
            delta,
            pos,
            modifiers: mods,
        });
        self.dispatch_chain(target, &ev, pos, text);
        if let Event::Pointer(pe) = &ev {
            self.forward_surface_pointer(target, pe);
        }
        self.request_redraw();
    }

    pub fn key(&self, key: Key, mods: Modifiers, text: &mut TextSystem) {
        if key == Key::ESCAPE && self.inner.active_drag.borrow().is_some() {
            self.cancel_drag(text);
            return;
        }
        let esc = self.inner.overlays.borrow().escape_dismiss_id();
        if key == Key::ESCAPE
            && let Some(id) = esc
        {
            self.dismiss_overlay(id);
            return;
        }
        if key == Key::TAB && !self.focused_accepts_tab() {
            self.focus_next(mods.contains(Modifiers::SHIFT));
            self.request_redraw();
            return;
        }
        let st = self.inner.interact.get();
        let Some(f) = st.focus else { return };
        if !self.is_alive(f) {
            return;
        }
        let ev = Event::Key(KeyEvent {
            key,
            modifiers: mods,
        });
        self.dispatch_chain(f, &ev, Point::ZERO, text);
        if let Event::Key(ke) = &ev {
            self.forward_surface_key(f, ke);
        }
        self.request_redraw();
    }

    /// Delivers a key release to the focused element.
    ///
    /// Unlike [`Self::key`] this skips TAB focus navigation, accelerator
    /// handling and undo/overlay shortcuts: a release only tells hold-to-act
    /// controls that the key is no longer down. GPU surfaces receive it through
    /// [`SurfaceInputBinding::on_key_up`] when they registered one.
    pub fn key_up(&self, key: Key, mods: Modifiers, text: &mut TextSystem) {
        let st = self.inner.interact.get();
        let Some(f) = st.focus else { return };
        if !self.is_alive(f) {
            return;
        }
        let ev = Event::KeyUp(KeyEvent {
            key,
            modifiers: mods,
        });
        self.dispatch_chain(f, &ev, Point::ZERO, text);
        if let Event::KeyUp(ke) = &ev {
            self.forward_surface_key_up(f, ke);
        }
        self.request_redraw();
    }

    pub fn ime(&self, event: ImeEvent, text: &mut TextSystem) {
        let st = self.inner.interact.get();
        let Some(f) = st.focus else { return };
        if !self.is_alive(f) {
            return;
        }
        let ev = Event::Ime(event);

        let cursor = st.cursor;
        self.dispatch_chain(f, &ev, cursor, text);
        self.request_redraw();
    }

    pub fn files_hovered(&self, paths: Vec<std::path::PathBuf>, pos: Point, text: &mut TextSystem) {
        let Some(target) = self.hit_test(pos) else {
            return;
        };
        let ev = Event::FilesHovered {
            paths,
            position: pos,
        };
        self.dispatch_chain(target, &ev, pos, text);
        self.request_redraw();
    }

    pub fn files_dropped(&self, paths: Vec<std::path::PathBuf>, pos: Point, text: &mut TextSystem) {
        let Some(target) = self.hit_test(pos) else {
            return;
        };
        let ev = Event::FilesDropped {
            paths,
            position: pos,
        };
        self.dispatch_chain(target, &ev, pos, text);
        self.request_redraw();
    }

    pub fn files_cancelled(&self, text: &mut TextSystem) {
        let pos = self.inner.interact.get().cursor;
        let ev = Event::FilesCancelled;
        if let Some(target) = self.hit_test(pos) {
            self.dispatch_chain(target, &ev, pos, text);
        }
        self.request_redraw();
    }

    pub fn ime_cursor_rect(&self) -> Option<Rect> {
        let st = self.inner.interact.get();
        let f = st.focus?;
        let caret = self.view_rc(f).and_then(|v| v.ime_caret_rect_erased());
        caret.or_else(|| self.rect_of(f))
    }

    pub fn overlay_show(&self, entry: OverlayEntry) -> OverlayId {
        let transient = entry.transient;
        let view = entry.view.clone_inner();
        let value = unwrap_any(view);
        let el = self.alloc(value, None, 0, 0);
        if let Some(v) = self.view_rc(el) {
            self.build_with(el, v);
        }
        if let Some(v) = self.view_rc(el) {
            let type_name = v.type_name().to_string();
            if std::panic::catch_unwind(AssertUnwindSafe(|| {
                v.on_mount();
            }))
            .is_err()
            {
                self.record_error(el, type_name, "on_mount panicked".to_string());
            }
        }
        self.apply_autofocus(el);
        entry.element.set(Some(el));
        let id = self.inner.overlays.borrow_mut().insert(entry);
        let _ = transient;
        self.inner
            .damage
            .borrow_mut()
            .mark(Dirty::PAINT | Dirty::OVERLAY);
        // Transient overlays paint in exactly one frame, so they need a frame
        // request just like persistent ones — without it the event that opened
        // the overlay never scheduled the paint that would show it.
        self.request_redraw();
        id
    }

    pub fn overlay_hide(&self, id: OverlayId) -> bool {
        let Some(entry) = self.inner.overlays.borrow_mut().remove(id) else {
            return false;
        };
        if let Some(el) = entry.element.get() {
            self.unmount_subtree(el);
        }
        self.request_redraw();
        true
    }

    pub fn overlay_rect(&self, id: OverlayId) -> Option<Rect> {
        self.inner.overlays.borrow().get(id).map(|e| e.rect.get())
    }

    pub fn overlay_exists(&self, id: OverlayId) -> bool {
        self.inner.overlays.borrow().get(id).is_some()
    }

    pub fn overlay_element(&self, id: OverlayId) -> Option<ElementId> {
        self.inner
            .overlays
            .borrow()
            .get(id)
            .and_then(|e| e.element.get())
    }

    pub fn accessibility_tree(&self) -> Vec<crate::a11y::AccessibleNode> {
        let Some(root) = self.inner.root.get() else {
            return Vec::new();
        };
        let mut out = self.accessibility_children(root);
        // Overlays (dialogs, menus, tooltips) hang off the tree, not under
        // the root, so their content is appended after it.
        for id in self.overlay_ids() {
            if let Some(el) = self.overlay_element(id)
                && self.is_alive(el)
            {
                out.extend(self.accessibility_node(el));
            }
        }
        out
    }

    fn accessibility_node(&self, el: ElementId) -> Vec<crate::a11y::AccessibleNode> {
        let kids = self.accessibility_children(el);
        match self.view_rc(el).and_then(|v| v.accessibility_erased()) {
            Some(a) => vec![crate::a11y::AccessibleNode {
                element: el,
                role: a.role,
                label: a.label,
                value: a.value,
                caret: a.caret,
                selection: a.selection,
                disabled: a.disabled,
                children: kids,
            }],
            None => kids,
        }
    }

    fn accessibility_children(&self, el: ElementId) -> Vec<crate::a11y::AccessibleNode> {
        let mut out = Vec::new();
        for child in self.children(el) {
            if !self.is_alive(child) {
                continue;
            }
            out.extend(self.accessibility_node(child));
        }
        out
    }

    /// Element that currently owns keyboard focus.
    pub fn focused_element(&self) -> Option<ElementId> {
        self.inner
            .interact
            .get()
            .focus
            .filter(|&el| self.is_alive(el))
    }

    pub fn overlay_ids(&self) -> Vec<OverlayId> {
        self.inner.overlays.borrow().ordered_ids()
    }

    pub fn overlay_count(&self) -> usize {
        self.inner.overlays.borrow().len()
    }

    pub fn overlay_set_position(&self, id: OverlayId, x: f32, y: f32) -> bool {
        let ok = self.inner.overlays.borrow_mut().set_offset(id, (x, y));
        if ok {
            self.request_redraw();
        }
        ok
    }

    pub fn begin_pending(
        &self,
        source: ElementId,
        payload: DragPayload,
        origin: Point,
        source_rect: Rect,
        options: DragOptions,
    ) {
        if self.inner.active_drag.borrow().is_some() || !self.is_alive(source) {
            return;
        }
        *self.inner.pending_drag.borrow_mut() = Some(PendingDrag {
            source,
            origin,
            source_rect,
            payload,
            preview: options.preview,
            threshold: options.threshold,
        });
    }

    pub fn current_drag(&self) -> Option<DragSession> {
        self.inner
            .active_drag
            .borrow()
            .as_ref()
            .map(ActiveDrag::snapshot)
    }

    pub fn has_pending_drag(&self) -> bool {
        self.inner.pending_drag.borrow().is_some()
    }

    pub fn drag_target_contains(&self, el: ElementId) -> bool {
        let Some(target) = self
            .inner
            .active_drag
            .borrow()
            .as_ref()
            .and_then(|a| a.target)
        else {
            return false;
        };
        let mut cur = Some(el);
        while let Some(e) = cur {
            if e == target {
                return true;
            }
            cur = self.parent_of(e);
        }
        false
    }

    pub fn drop_target_at(&self, pos: Point, payload: &DragPayload) -> Option<ElementId> {
        let mut cur = self.hit_test(pos);
        while let Some(el) = cur {
            if self.is_alive(el)
                && self
                    .view_rc(el)
                    .is_some_and(|v| v.accepts_drop_erased(payload))
            {
                return Some(el);
            }
            cur = self.parent_of(el);
        }
        None
    }

    pub fn cancel_drag(&self, text: &mut TextSystem) {
        let (source, current, target, modifiers) = {
            let guard = self.inner.active_drag.borrow();
            let Some(act) = guard.as_ref() else {
                drop(guard);
                self.inner.pending_drag.borrow_mut().take();
                return;
            };
            (act.source, act.current, act.target, act.modifiers)
        };
        self.notify_drag_target_change(target, None, current, modifiers, text);
        if let Some(src) = source.filter(|s| self.is_alive(*s)) {
            self.call_drag_end(
                src,
                DragEnd {
                    dropped: false,
                    cancelled: true,
                },
                current,
                text,
            );
        }
        let active = self.inner.active_drag.borrow_mut().take();
        self.inner.pending_drag.borrow_mut().take();
        if let Some(act) = active
            && let Some(pv) = act.preview
        {
            self.overlay_hide(pv);
        }
        let mut st = self.inner.interact.get();
        st.pressed = None;
        st.captured = None;
        self.inner.interact.set(st);
        self.request_redraw();
    }

    fn poll_pending(&self, current: Point, modifiers: Modifiers, text: &mut TextSystem) {
        if self.inner.active_drag.borrow().is_some() {
            self.update_active(current, modifiers, text);
            return;
        }
        let pending = self.inner.pending_drag.borrow_mut().take();
        let Some(p) = pending else { return };
        if !self.is_alive(p.source) {
            return;
        }
        if !exceeded_threshold(p.origin, current, p.threshold) {
            *self.inner.pending_drag.borrow_mut() = Some(p);
            return;
        }
        let grab = grab_offset(p.origin, p.source_rect);
        let id = DragId(self.inner.next_drag_id.get());
        self.inner.next_drag_id.set(id.0 + 1);
        let preview = p.preview.map(|view| {
            let at = preview_origin(current, grab);
            self.overlay_show(
                OverlayEntry::new(view)
                    .at(at.x, at.y)
                    .layer(OverlayLayer::DragPreview)
                    .input_mode(InputMode::Passthrough),
            )
        });
        let target = self.drop_target_at(current, &p.payload);
        *self.inner.active_drag.borrow_mut() = Some(ActiveDrag {
            id,
            payload: p.payload,
            source: Some(p.source),
            origin: p.origin,
            grab_offset: grab,
            current,
            modifiers,
            target,
            preview,
        });

        let mut st = self.inner.interact.get();
        st.captured = Some(p.source);
        self.inner.interact.set(st);
        self.call_drag_start(p.source, current, text);
        self.notify_drag_target_change(None, target, current, modifiers, text);
        if let Some(t) = target {
            self.call_drag_over(t, current, modifiers, text);
        }
        self.request_redraw();
    }

    fn update_active(&self, current: Point, modifiers: Modifiers, text: &mut TextSystem) {
        let (target, old_target, preview_move) = {
            let mut guard = self.inner.active_drag.borrow_mut();
            let Some(act) = guard.as_mut() else {
                return;
            };
            let old = act.target;
            act.current = current;
            act.modifiers = modifiers;
            let t = self.drop_target_at(current, &act.payload);
            act.target = t;
            let mv = act
                .preview
                .map(|id| (id, preview_origin(current, act.grab_offset)));
            (t, old, mv)
        };
        if let Some((id, at)) = preview_move {
            self.overlay_set_position(id, at.x, at.y);
        }
        self.notify_drag_target_change(old_target, target, current, modifiers, text);
        if let Some(t) = target {
            self.call_drag_over(t, current, modifiers, text);
        }
        self.request_redraw();
    }

    fn finish_drop(&self, current: Point, modifiers: Modifiers, text: &mut TextSystem) -> bool {
        let (payload, target) = {
            let guard = self.inner.active_drag.borrow();
            let Some(act) = guard.as_ref() else {
                return false;
            };
            let target = act.target.filter(|t| self.is_alive(*t));
            (act.payload.clone(), target)
        };

        let target = target.or_else(|| self.drop_target_at(current, &payload));
        let mut dropped = false;
        if let Some(t) = target {
            let rect = self.rect_of(t).unwrap_or(Rect::ZERO);
            let pos = DropPosition::in_rect(current, rect, modifiers);
            dropped = self.call_drop(t, pos, text);
        }
        let (source, preview, old_target, session_modifiers) = {
            let mut guard = self.inner.active_drag.borrow_mut();
            match guard.take() {
                Some(act) => (act.source, act.preview, act.target, act.modifiers),

                None => return true,
            }
        };
        self.inner.pending_drag.borrow_mut().take();
        if let Some(pv) = preview {
            self.overlay_hide(pv);
        }
        let mut st = self.inner.interact.get();
        st.pressed = None;
        st.captured = None;
        st.hovered = self.hit_test(current);
        self.inner.interact.set(st);
        self.notify_drag_target_change(old_target, None, current, session_modifiers, text);
        if let Some(src) = source.filter(|s| self.is_alive(*s)) {
            self.call_drag_end(
                src,
                DragEnd {
                    dropped,
                    cancelled: false,
                },
                current,
                text,
            );
        }
        self.request_redraw();
        true
    }

    fn drag_ctx_parts(&self, el: ElementId) -> (VisualState, bool, Rect, Environment) {
        let (state, hover_self) = self.view_state(el);
        let rect = {
            let arena = self.inner.arena.borrow();
            arena.get(el).map(|e| e.rect.get()).unwrap_or(Rect::ZERO)
        };
        let env = self.inner.environment.borrow().clone();
        (state, hover_self, rect, env)
    }

    fn call_drag_target_event(
        &self,
        el: ElementId,
        current: Point,
        modifiers: Modifiers,
        text: &mut TextSystem,
        label: &str,
        invoke: impl FnOnce(&dyn ErasedView, DropPosition, &mut EventCtx),
    ) {
        let Some(v) = self.view_rc(el) else { return };
        let cells = DispatchCells::new();
        let (state, hover_self, rect, env) = self.drag_ctx_parts(el);
        let mut ctx = EventCtx {
            phase: EventPhase::Target,
            element: el,
            state,
            hover_self,
            pos: current,
            rect,
            environment: &env,
            window: self.inner.window.get(),
            stopped: &cells.stopped,
            handled: &cells.handled,
            capture_req: &cells.capture_req,
            release_req: &cells.release_req,
            focus_req: &cells.focus_req,
            text,
            runtime: self,
        };
        let pos = DropPosition::in_rect(current, rect, modifiers);
        let type_name = v.type_name().to_string();
        if std::panic::catch_unwind(AssertUnwindSafe(|| {
            invoke(v.as_ref(), pos, &mut ctx);
        }))
        .is_err()
        {
            self.record_error(el, type_name, format!("{label} panicked"));
        }
    }

    fn drag_target_chain(&self, target: Option<ElementId>) -> Vec<ElementId> {
        let mut chain = Vec::new();
        let mut cur = target;
        while let Some(el) = cur {
            if self.is_alive(el) {
                chain.push(el);
            }
            cur = self.parent_of(el);
        }
        chain
    }

    fn notify_drag_target_change(
        &self,
        old: Option<ElementId>,
        new: Option<ElementId>,
        current: Point,
        modifiers: Modifiers,
        text: &mut TextSystem,
    ) {
        if old == new {
            return;
        }
        let old_chain = self.drag_target_chain(old);
        let new_chain = self.drag_target_chain(new);
        for el in old_chain.iter().filter(|el| !new_chain.contains(el)) {
            self.call_drag_target_event(
                *el,
                current,
                modifiers,
                text,
                "on_drag_leave",
                |v, pos, ctx| v.on_drag_leave_erased(pos, ctx),
            );
        }
        for el in new_chain.iter().rev().filter(|el| !old_chain.contains(el)) {
            self.call_drag_target_event(
                *el,
                current,
                modifiers,
                text,
                "on_drag_enter",
                |v, pos, ctx| v.on_drag_enter_erased(pos, ctx),
            );
        }
    }

    fn call_drag_start(&self, el: ElementId, pos: Point, text: &mut TextSystem) {
        let Some(v) = self.view_rc(el) else { return };
        let cells = DispatchCells::new();
        let (state, hover_self, rect, env) = self.drag_ctx_parts(el);
        let mut ctx = EventCtx {
            phase: EventPhase::Target,
            element: el,
            state,
            hover_self,
            pos,
            rect,
            environment: &env,
            window: self.inner.window.get(),
            stopped: &cells.stopped,
            handled: &cells.handled,
            capture_req: &cells.capture_req,
            release_req: &cells.release_req,
            focus_req: &cells.focus_req,
            text,
            runtime: self,
        };
        let type_name = v.type_name().to_string();
        if std::panic::catch_unwind(AssertUnwindSafe(|| {
            v.on_drag_start_erased(&mut ctx);
        }))
        .is_err()
        {
            self.record_error(el, type_name, "on_drag_start panicked".to_string());
        }
    }

    fn call_drag_over(
        &self,
        el: ElementId,
        current: Point,
        modifiers: Modifiers,
        text: &mut TextSystem,
    ) {
        let Some(v) = self.view_rc(el) else { return };
        let cells = DispatchCells::new();
        let (state, hover_self, rect, env) = self.drag_ctx_parts(el);
        let mut ctx = EventCtx {
            phase: EventPhase::Target,
            element: el,
            state,
            hover_self,
            pos: current,
            rect,
            environment: &env,
            window: self.inner.window.get(),
            stopped: &cells.stopped,
            handled: &cells.handled,
            capture_req: &cells.capture_req,
            release_req: &cells.release_req,
            focus_req: &cells.focus_req,
            text,
            runtime: self,
        };
        let pos = DropPosition::in_rect(current, rect, modifiers);
        let type_name = v.type_name().to_string();
        if std::panic::catch_unwind(AssertUnwindSafe(|| {
            v.on_drag_over_erased(pos, &mut ctx);
        }))
        .is_err()
        {
            self.record_error(el, type_name, "on_drag_over panicked".to_string());
        }
    }

    fn call_drop(&self, el: ElementId, pos: DropPosition, text: &mut TextSystem) -> bool {
        let Some(v) = self.view_rc(el) else {
            return false;
        };
        let cells = DispatchCells::new();
        let (state, hover_self, rect, env) = self.drag_ctx_parts(el);
        let mut ctx = EventCtx {
            phase: EventPhase::Target,
            element: el,
            state,
            hover_self,
            pos: pos.global,
            rect,
            environment: &env,
            window: self.inner.window.get(),
            stopped: &cells.stopped,
            handled: &cells.handled,
            capture_req: &cells.capture_req,
            release_req: &cells.release_req,
            focus_req: &cells.focus_req,
            text,
            runtime: self,
        };
        let type_name = v.type_name().to_string();
        if std::panic::catch_unwind(AssertUnwindSafe(|| {
            v.on_drop_erased(pos, &mut ctx);
        }))
        .is_err()
        {
            self.record_error(el, type_name, "on_drop panicked".to_string());
            return false;
        }
        cells.handled.get()
    }

    fn call_drag_end(&self, el: ElementId, end: DragEnd, current: Point, text: &mut TextSystem) {
        let Some(v) = self.view_rc(el) else { return };
        let cells = DispatchCells::new();
        let (state, hover_self, rect, env) = self.drag_ctx_parts(el);
        let mut ctx = EventCtx {
            phase: EventPhase::Target,
            element: el,
            state,
            hover_self,
            pos: current,
            rect,
            environment: &env,
            window: self.inner.window.get(),
            stopped: &cells.stopped,
            handled: &cells.handled,
            capture_req: &cells.capture_req,
            release_req: &cells.release_req,
            focus_req: &cells.focus_req,
            text,
            runtime: self,
        };
        let type_name = v.type_name().to_string();
        if std::panic::catch_unwind(AssertUnwindSafe(|| {
            v.on_drag_end_erased(end, &mut ctx);
        }))
        .is_err()
        {
            self.record_error(el, type_name, "on_drag_end panicked".to_string());
        }
    }

    fn layout_overlays(&self, viewport: Rect, ctx: &mut LayoutCtx) {
        for id in self.inner.overlays.borrow().ordered_ids() {
            self.layout_one_overlay(id, viewport, ctx);
        }
    }

    fn layout_one_overlay(&self, id: OverlayId, viewport: Rect, ctx: &mut LayoutCtx) {
        let (anchor, placement, position, offset, overflow, el) = {
            let store = self.inner.overlays.borrow();
            let Some(e) = store.get(id) else { return };
            let Some(el) = e.element.get() else { return };
            (e.anchor, e.placement, e.position, e.offset, e.overflow, el)
        };

        let anchor_rect = match anchor {
            Anchor::View(aid) => match self.rect_of(aid) {
                Some(r) => r,

                None => {
                    self.record_error(
                        el,
                        "Overlay".to_string(),
                        "dead Anchor::View: overlay falls back to (0,0); recreate entry with live ctx.element".to_string(),
                    );
                    Rect::ZERO
                }
            },
            _ => self.resolve_anchor(anchor, viewport),
        };

        let measured = self.measure(el, Constraints::UNBOUNDED, ctx);

        let pos = compute_position(
            position,
            placement,
            anchor_rect,
            measured,
            viewport,
            offset,
            overflow,
        );
        let rect = Rect::new(pos, measured);

        self.arrange(el, rect, ctx);

        if let Some(e) = self.inner.overlays.borrow().get(id) {
            e.rect.set(rect);
        }
    }

    fn resolve_anchor(&self, anchor: Anchor, viewport: Rect) -> Rect {
        match anchor {
            Anchor::View(id) => self.rect_of(id).unwrap_or(Rect::ZERO),
            Anchor::Rect(r) => r,
            Anchor::Point(p) => Rect::new(p, Size::ZERO),
            Anchor::Cursor => Rect::new(self.inner.interact.get().cursor, Size::ZERO),
            Anchor::Viewport => viewport,
        }
    }

    fn hit_overlays(&self, pos: Point) -> Option<ElementId> {
        for id in self.inner.overlays.borrow().ordered_ids().into_iter().rev() {
            let (mode, el, rect) = {
                let store = self.inner.overlays.borrow();
                let Some(e) = store.get(id) else { continue };
                let Some(el) = e.element.get() else { continue };
                (e.input_mode, el, e.rect.get())
            };
            match mode {
                InputMode::Passthrough => continue,
                InputMode::Modal => {
                    if rect.contains(pos)
                        && let Some(hit) = self.hit_rec(el, pos)
                    {
                        return Some(hit);
                    }
                    return Some(el);
                }
                InputMode::Interactive => {
                    if rect.contains(pos)
                        && let Some(hit) = self.hit_rec(el, pos)
                    {
                        return Some(hit);
                    }
                }
            }
        }
        None
    }

    fn interaction_target_within(
        &self,
        subtree: ElementId,
        target: Option<ElementId>,
    ) -> Option<u64> {
        let target = target?;
        let mut cur = Some(target);
        let mut walked = 0u32;
        while let Some(e) = cur {
            if e == subtree {
                return Some(target.key());
            }
            cur = self.parent_of(e);
            walked += 1;
            if walked > 4096 {
                break;
            }
        }
        None
    }

    fn hover_chain(&self) -> Vec<ElementId> {
        let Some(hovered) = self.inner.interact.get().hovered else {
            return Vec::new();
        };
        let arena = self.inner.arena.borrow();
        let mut chain = Vec::new();
        let mut cur = Some(hovered);
        let mut walked = 0;
        while let Some(e) = cur {
            chain.push(e);
            cur = arena.get(e).and_then(|el| el.parent);
            walked += 1;
            if walked > 4096 {
                break;
            }
        }
        chain
    }

    /// Whether the focused element is a text input.
    ///
    /// Hosts use this to suppress plain-key accelerators while the user is
    /// typing. Command shortcuts remain available.
    pub fn text_input_focused(&self) -> bool {
        let st = self.inner.interact.get();
        st.focus
            .and_then(|f| self.view_rc(f))
            .is_some_and(|v| v.accepts_text_input_erased())
    }

    pub fn focus_in_subtree(&self, el: ElementId) -> bool {
        let st = self.inner.interact.get();
        let Some(f) = st.focus else { return false };
        if f == el {
            return true;
        }
        let mut cur = self.parent_of(f);
        while let Some(e) = cur {
            if e == el {
                return true;
            }
            cur = self.parent_of(e);
        }
        false
    }

    pub fn parent_of(&self, el: ElementId) -> Option<ElementId> {
        self.inner.arena.borrow().get(el)?.parent
    }

    fn focused_accepts_tab(&self) -> bool {
        let st = self.inner.interact.get();
        let Some(f) = st.focus else { return false };
        if !self.is_alive(f) {
            return false;
        }
        self.view_rc(f).is_some_and(|v| v.accepts_tab_erased())
    }

    fn nearest_focusable(&self, mut el: ElementId) -> Option<ElementId> {
        loop {
            if let Some(v) = self.view_rc(el)
                && v.focusable_erased()
            {
                return Some(el);
            }
            {
                let p = self.parent_of(el)?;
                el = p
            }
        }
    }

    fn nearest_trap_scope(&self, mut el: ElementId) -> Option<ElementId> {
        loop {
            if let Some(v) = self.view_rc(el)
                && v.focus_trap_erased()
            {
                return Some(el);
            }
            {
                let p = self.parent_of(el)?;
                el = p
            }
        }
    }

    fn collect_focusables(&self, el: ElementId, out: &mut Vec<ElementId>) {
        if let Some(v) = self.view_rc(el)
            && v.focusable_erased()
        {
            out.push(el);
        }
        for c in self.children(el) {
            self.collect_focusables(c, out);
        }
    }

    pub fn focus_next(&self, backward: bool) {
        let mut st = self.inner.interact.get();

        let mut f = Vec::new();
        let scope = st.focus.and_then(|c| self.nearest_trap_scope(c));
        match scope {
            Some(s) => self.collect_focusables(s, &mut f),
            None => {
                if let Some(root) = self.inner.root.get() {
                    self.collect_focusables(root, &mut f);
                }
            }
        }
        if f.is_empty() {
            return;
        }
        let len = f.len();
        let next = match st.focus.and_then(|c| f.iter().position(|&e| e == c)) {
            Some(i) if backward => (i + len - 1) % len,
            Some(i) => (i + 1) % len,
            None => 0,
        };
        st.focus = Some(f[next]);
        self.inner.interact.set(st);
        self.dismiss_focus_lost(st.focus);
    }

    /// Focuses `el` when its view asked for autofocus on mount.
    fn apply_autofocus(&self, el: ElementId) {
        if self.view_rc(el).is_some_and(|v| v.autofocus_erased()) {
            self.set_focus(Some(el));
        }
    }

    pub fn set_focus(&self, el: Option<ElementId>) {
        let mut st = self.inner.interact.get();
        let old = st.focus;
        st.focus = el;
        self.inner.interact.set(st);
        for previous in [old, el].into_iter().flatten() {
            self.mark_damage(previous, Dirty::PAINT);
        }
        self.request_redraw();
        self.dismiss_focus_lost(el);
    }

    fn target_in_overlay(&self, target: ElementId, overlay_el: Option<ElementId>) -> bool {
        let Some(root) = overlay_el else { return false };
        let mut cur = Some(target);
        while let Some(el) = cur {
            if el == root {
                return true;
            }
            cur = self.parent_of(el);
        }
        false
    }

    fn dismiss_overlay(&self, id: OverlayId) {
        let on_dismiss = self
            .inner
            .overlays
            .borrow()
            .get(id)
            .and_then(|e| e.on_dismiss.clone());
        if let Some(cb) = on_dismiss {
            cb();
        }
        self.overlay_hide(id);
    }

    fn dismiss_focus_lost(&self, target: Option<ElementId>) {
        let ids = self.inner.overlays.borrow().focus_lost_ids(target, |el| {
            target.is_some_and(|t| self.target_in_overlay(t, el))
        });
        for id in ids {
            self.dismiss_overlay(id);
        }
    }

    fn auto_capture(&self, target: ElementId) -> Option<ElementId> {
        let mut cur = Some(target);
        while let Some(el) = cur {
            if let Some(v) = self.view_rc(el)
                && v.captures_pointer_ctx_erased(self, el)
            {
                return Some(el);
            }
            cur = self.parent_of(el);
        }
        None
    }

    fn view_state(&self, el: ElementId) -> (VisualState, bool) {
        let st = self.inner.interact.get();
        let mut vs = VisualState::default();
        vs.hovered = self.hovered_within(el, st.hovered);
        vs.hover_self = st.hovered == Some(el);
        vs.pressed = st.pressed == Some(el);
        vs.focused = st.focus == Some(el);
        (vs, st.hovered == Some(el))
    }

    /// True when the pointer is over `el` or over one of its descendants.
    ///
    /// A container must keep its hover state while the pointer is on a child,
    /// including children that live in an overlay layer. The hover chain for
    /// overlay elements walks up to the overlay root just like the main tree,
    /// so checking ancestors fixes hover inside menus and popovers.
    fn hovered_within(&self, el: ElementId, hovered: Option<ElementId>) -> bool {
        let Some(mut cur) = hovered else {
            return false;
        };
        let mut walked = 0u32;
        loop {
            if cur == el {
                return true;
            }
            let Some(parent) = self.parent_of(cur) else {
                return false;
            };
            cur = parent;
            walked += 1;
            if walked > 4096 {
                return false;
            }
        }
    }

    pub fn visual_state(&self, el: ElementId) -> VisualState {
        self.view_state(el).0
    }

    fn call_on_event(
        &self,
        el: ElementId,
        event: &Event,
        phase: EventPhase,
        pos: Point,
        cells: &DispatchCells,
        text: &mut TextSystem,
    ) {
        let Some(v) = self.view_rc(el) else { return };
        let (state, hover_self) = self.view_state(el);
        let rect = {
            let arena = self.inner.arena.borrow();
            arena.get(el).map(|e| e.rect.get()).unwrap_or(Rect::ZERO)
        };

        let env = self.inner.environment.borrow().clone();
        let mut ctx = EventCtx {
            phase,
            element: el,
            state,
            hover_self,
            pos,
            rect,
            environment: &env,
            window: self.inner.window.get(),
            stopped: &cells.stopped,
            handled: &cells.handled,
            capture_req: &cells.capture_req,
            release_req: &cells.release_req,
            focus_req: &cells.focus_req,
            text,
            runtime: self,
        };

        let type_name = v.type_name().to_string();
        if std::panic::catch_unwind(AssertUnwindSafe(|| {
            v.on_event_erased(event, &mut ctx);
        }))
        .is_err()
        {
            let msg = format!("on_event panicked ({phase:?})");
            self.record_error(el, type_name, msg);
        }
    }

    fn dispatch_chain(&self, target: ElementId, event: &Event, pos: Point, text: &mut TextSystem) {
        let mut path = vec![target];
        while let Some(last) = path.last() {
            let Some(p) = self.parent_of(*last) else {
                break;
            };
            path.push(p);
        }
        path.reverse();
        let n = path.len();
        let cells = DispatchCells::new();

        for &el in &path[..n - 1] {
            if cells.stopped.get() || cells.handled.get() {
                self.apply_dispatch_requests(target, &cells);
                return;
            }
            self.call_on_event(el, event, EventPhase::Capture, pos, &cells, text);
        }
        if !(cells.stopped.get() || cells.handled.get()) {
            self.call_on_event(target, event, EventPhase::Target, pos, &cells, text);
        }
        for &el in path[..n - 1].iter().rev() {
            if cells.stopped.get() || cells.handled.get() {
                break;
            }
            self.call_on_event(el, event, EventPhase::Bubble, pos, &cells, text);
        }
        self.apply_dispatch_requests(target, &cells);
    }

    fn dispatch_single(
        &self,
        el: ElementId,
        event: &Event,
        pos: Point,
        text: &mut TextSystem,
    ) -> bool {
        let cells = DispatchCells::new();
        self.call_on_event(el, event, EventPhase::Target, pos, &cells, text);
        self.apply_dispatch_requests(el, &cells);
        cells.handled.get() || cells.stopped.get()
    }

    fn apply_dispatch_requests(&self, el: ElementId, cells: &DispatchCells) {
        let mut st = self.inner.interact.get();
        if cells.release_req.get() {
            if st.captured == Some(el) {
                st.captured = None;
            }
        } else if let Some(req) = cells.capture_req.get() {
            st.captured = Some(req);
        }
        if cells.focus_req.get() {
            st.focus = Some(el);
        }
        self.inner.interact.set(st);
    }

    pub fn pointer_cancel(&self, text: &mut TextSystem) {
        let captured = self.inner.interact.get().captured;
        if let Some(c) = captured {
            let pos = self.inner.interact.get().cursor;
            let ev = Event::Pointer(PointerEvent::Cancel);
            let _ = self.dispatch_single(c, &ev, pos, text);
        }
        self.inner.pending_drag.borrow_mut().take();
        if self.inner.active_drag.borrow().is_some() {
            self.cancel_drag(text);
            return;
        }
        let mut st = self.inner.interact.get();
        st.pressed = None;
        st.captured = None;
        st.hovered = None;
        self.inner.interact.set(st);
        self.request_redraw();
    }

    pub fn measure_node(
        &self,
        el: ElementId,
        constraints: Constraints,
        ctx: &mut LayoutCtx,
    ) -> Size {
        self.measure(el, constraints, ctx)
    }

    pub fn arrange_node(&self, el: ElementId, rect: Rect, ctx: &mut LayoutCtx) {
        self.arrange(el, rect, ctx)
    }

    pub(crate) fn layout_epoch(&self) -> u64 {
        self.inner.layout_epoch.get()
    }

    pub(crate) fn translate_subtree(&self, root: ElementId, delta: Vec2) {
        if delta == Vec2::ZERO {
            return;
        }
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            let children = {
                let mut arena = self.inner.arena.borrow_mut();
                let Some(e) = arena.get_mut(id) else {
                    continue;
                };
                e.rect.set(e.rect.get().translate(delta));
                e.children.clone()
            };
            stack.extend(children);
        }
    }

    pub(crate) fn child_layout_style(&self, el: ElementId) -> LayoutStyle {
        let Some(view) = self.view_rc(el) else {
            return LayoutStyle::default();
        };
        let mut style = view.layout_style_ctx_erased(self, el);
        if view.is_leaf() || !(style.width.is_fit() || style.height.is_fit()) {
            return style;
        }
        // Length + first-child probes instead of cloning the child list:
        // this runs for every fit-sized container on every measure.
        if self.children_len(el) != 1 {
            return style;
        }
        let Some(first) = self.child_at(el, 0) else {
            return style;
        };
        let child_style = self
            .view_rc(first)
            .map(|v| v.layout_style_ctx_erased(self, first))
            .unwrap_or_default();
        if style.width.is_fit() && child_style.width.is_fill() {
            style.width = child_style.width;
        }
        if style.height.is_fit() && child_style.height.is_fill() {
            style.height = child_style.height;
        }
        style
    }

    pub fn check_root_fill(&self, root: ElementId, bounds: Rect, measured: Size) -> bool {
        let style = self.child_layout_style(root);
        let fill_w = style.width.is_fill();
        let fill_h = style.height.is_fill();
        if fill_w && fill_h {
            return true;
        }
        let gap_w = bounds.size.width - measured.width;
        let gap_h = bounds.size.height - measured.height;

        if gap_w <= 1.0 && gap_h <= 1.0 {
            return true;
        }
        let type_name = self.type_name_of(root).unwrap_or_else(|| "?".into());
        log::warn!(
            "sequoia-view: root `{type_name}` has no fill_size (width_fill={fill_w}, height_fill={fill_h}); \
             measured {measured:?} with window {:?} — unpainted background. Add `.fill_size()` to the root.",
            bounds.size
        );
        false
    }

    fn warn_if_root_not_fill(&self, root: ElementId, bounds: Rect, measured: Size) {
        let _ = self.check_root_fill(root, bounds, measured);
    }

    fn measure(&self, el: ElementId, constraints: Constraints, ctx: &mut LayoutCtx) -> Size {
        self.inner
            .measure_calls
            .set(self.inner.measure_calls.get().wrapping_add(1));
        // Fast path: a clean element with a cached size for these exact
        // constraints and style needs no work, and no panic isolation either
        // — nothing user-written runs beyond the style lookup that the
        // caching contract already trusts. Misses fall through to the
        // isolated slow path in `measure_inner` unchanged.
        if let Some(size) = self.measure_cache_probe(el, constraints) {
            return size;
        }
        match std::panic::catch_unwind(AssertUnwindSafe(|| {
            self.measure_inner(el, constraints, ctx)
        })) {
            Ok(s) => s,
            Err(_) => {
                let type_name = self.type_name_of(el).unwrap_or_else(|| "?".into());
                self.record_error(el, type_name, "measure panicked".to_string());
                Size::ZERO
            }
        }
    }

    /// Clean-element cache probe shared by `measure` (fast path) and the top
    /// of `measure_inner`. Returns the cached size on a constraints+style
    /// hit; a dirty or pending element always misses.
    fn measure_cache_probe(&self, el: ElementId, constraints: Constraints) -> Option<Size> {
        let clean = self
            .inner
            .arena
            .borrow()
            .get(el)
            .map(|e| e.dirty.is_empty())
            .unwrap_or(false);
        if !clean {
            return None;
        }
        // The style is part of the key: `layout_style_ctx` can depend
        // on the environment or on signals, and returning the cached
        // size without it pinned elements to a stale size.
        let style = self.child_layout_style(el);
        let tick = self.inner.measure_clock.get().wrapping_add(1);
        let mut measures = self.inner.measures.borrow_mut();
        let slot = measure_slot(&mut measures, el)?;
        let entries = slot.entries_get(el)?;
        let entry = entries
            .iter_mut()
            .find(|e| e.constraints == constraints && e.style == style)?;
        // `MAX_MEASURE_VARIANTS` evicts the least recently used
        // variant: stamping the hit keeps the variant this pass
        // keeps using from aging out when another probe variant is
        // stored, without moving the entry itself.
        entry.last_use = tick;
        self.inner.measure_clock.set(tick);
        let size = entry.size;
        self.inner
            .measure_hits
            .set(self.inner.measure_hits.get().wrapping_add(1));
        Some(size)
    }

    fn baseline_offset(&self, el: ElementId, width: f32, ctx: &mut LayoutCtx) -> Option<f32> {
        self.view_rc(el)
            .and_then(|v| v.baseline_offset_erased(ctx, width))
    }

    fn measure_inner(&self, el: ElementId, constraints: Constraints, ctx: &mut LayoutCtx) -> Size {
        // A leaf whose rebuild waited while it was off screen is now being
        // reached by layout (it became visible, or its size is needed), so
        // bring its content up to date before trusting any cached size.
        let pending = self
            .inner
            .arena
            .borrow()
            .get(el)
            .is_some_and(|e| e.dirty.needs_layout());
        if pending && let Some(v) = self.view_rc(el) {
            self.build_with(el, v);
            if let Some(e) = self.inner.arena.borrow_mut().get_mut(el) {
                e.dirty = Dirty::empty();
            }
            let mut s = self.inner.stats.get();
            s.rebuilds += 1;
            self.inner.stats.set(s);
        }

        if let Some(size) = self.measure_cache_probe(el, constraints) {
            return size;
        }
        let Some(v) = self.view_rc(el) else {
            return Size::ZERO;
        };
        let children = self.children(el);
        let style = self.child_layout_style(el);
        let container = v.container();
        let grid = v.grid();

        let dock = if grid.is_some() { None } else { v.dock() };

        let wrap = if grid.is_some() || dock.is_some() {
            None
        } else {
            v.wrap()
        };

        let masonry = if grid.is_some() || dock.is_some() || wrap.is_some() {
            None
        } else {
            v.masonry()
        };

        let flex = v.flex_weights().unwrap_or_default();
        let pre_placements = v.grid_placements().unwrap_or_default();
        let children_len = children.len();

        {
            let tick = self.inner.measure_clock.get().wrapping_add(1);
            let mut measures = self.inner.measures.borrow_mut();
            if let Some(slot) = measure_slot(&mut measures, el)
                && let Some(entries) = slot.entries_get(el)
                && let Some(entry) = entries.iter_mut().find(|e| {
                    e.constraints == constraints
                        && e.style == style
                        && e.container == container
                        && e.grid == grid
                        && e.placements == pre_placements
                        && e.dock == dock
                        && e.wrap == wrap
                        && e.masonry == masonry
                        && e.children_len == children_len
                })
            {
                entry.last_use = tick;
                self.inner.measure_clock.set(tick);
                let size = entry.size;
                self.inner
                    .measure_hits
                    .set(self.inner.measure_hits.get().wrapping_add(1));
                return size;
            }
        }

        ctx.set_available_width(constraints.max.width);
        let intrinsic = v.intrinsic_size(ctx);
        let avail = constraints.max;
        let mut w = match style.width {
            Length::Px(p) => p,
            Length::Percent(p) => {
                if avail.width.is_finite() && p.is_finite() {
                    (avail.width * p / 100.0).max(0.0)
                } else {
                    intrinsic.map(|i| i.width).unwrap_or(0.0)
                }
            }
            Length::Fill(_) => {
                if avail.width.is_finite() {
                    avail.width
                } else {
                    intrinsic.map(|i| i.width).unwrap_or(0.0)
                }
            }
            Length::Fit => intrinsic.map(|i| i.width).unwrap_or(0.0),
        };
        let mut h = match style.height {
            Length::Px(p) => p,
            Length::Percent(p) => {
                if avail.height.is_finite() && p.is_finite() {
                    (avail.height * p / 100.0).max(0.0)
                } else {
                    intrinsic.map(|i| i.height).unwrap_or(0.0)
                }
            }
            Length::Fill(_) => {
                if avail.height.is_finite() {
                    avail.height
                } else {
                    intrinsic.map(|i| i.height).unwrap_or(0.0)
                }
            }
            Length::Fit => intrinsic.map(|i| i.height).unwrap_or(0.0),
        };

        let content_width = matches!(style.width, Length::Fit)
            || (style.width.is_fill() && !avail.width.is_finite());
        let content_height = matches!(style.height, Length::Fit)
            || (style.height.is_fill() && !avail.height.is_finite());

        let apply_aspect = |mut w: f32, mut h: f32| -> (f32, f32) {
            if let Some(r) = style.aspect_ratio
                && r.is_finite()
                && r > 0.0
            {
                match (content_width, content_height) {
                    (true, false) => w = (h * r).max(0.0),
                    (false, true) => h = (w / r).max(0.0),
                    (true, true) => {
                        if w <= 0.0 && h > 0.0 {
                            w = (h * r).max(0.0);
                        } else if h <= 0.0 && w > 0.0 {
                            h = (w / r).max(0.0);
                        }
                    }
                    (false, false) => {}
                }
            }
            (w, h)
        };

        let eff_container: Option<ContainerStyle> =
            if grid.is_some() || dock.is_some() || wrap.is_some() || masonry.is_some() {
                None
            } else {
                container.or_else(|| {
                    if children.is_empty()
                        || intrinsic.is_some()
                        || (!content_width && !content_height)
                    {
                        None
                    } else {
                        Some(ContainerStyle::new(Axis::Vertical, 0.0))
                    }
                })
            };

        if let Some(cstyle) = eff_container
            && !children.is_empty()
            && !(intrinsic.is_some() && !content_width && !content_height)
            && !(v.contain_size_erased() && !content_width && !content_height)
        {
            let pad = style.padding;
            let inner_avail = Size::new(
                ((if content_width { avail.width } else { w }) - pad.horizontal_sum()).max(0.0),
                ((if content_height { avail.height } else { h }) - pad.vertical_sum()).max(0.0),
            );
            let (total_main, cross_max) = self.measure_children(
                el,
                &children,
                &cstyle,
                inner_avail,
                &flex,
                ctx,
                match cstyle.axis {
                    Axis::Horizontal => content_height,
                    Axis::Vertical => content_width,
                },
            );
            let (mw, mh) = match cstyle.axis {
                Axis::Horizontal => (total_main, cross_max),
                Axis::Vertical => (cross_max, total_main),
            };
            if content_width && intrinsic.is_none() {
                w = mw + pad.horizontal_sum();
            }
            if content_height && intrinsic.is_none() {
                h = mh + pad.vertical_sum();
            }
        }

        let placements = v.grid_placements().unwrap_or_default();
        if let Some(ref gstyle) = grid
            && !children.is_empty()
            && !(intrinsic.is_some() && !content_width && !content_height)
            && !(v.contain_size_erased() && !content_width && !content_height)
        {
            let pad = style.padding;
            let inner_avail = Size::new(
                ((if content_width { avail.width } else { w }) - pad.horizontal_sum()).max(0.0),
                ((if content_height { avail.height } else { h }) - pad.vertical_sum()).max(0.0),
            );
            let (gw, gh) = self.measure_grid(el, &children, gstyle, &placements, inner_avail, ctx);
            if content_width && intrinsic.is_none() {
                w = gw + pad.horizontal_sum();
            }
            if content_height && intrinsic.is_none() {
                h = gh + pad.vertical_sum();
            }
        }

        if let Some(ref dstyle) = dock
            && !children.is_empty()
            && !(intrinsic.is_some() && !content_width && !content_height)
            && !(v.contain_size_erased() && !content_width && !content_height)
        {
            let pad = style.padding;
            let inner_avail = Size::new(
                ((if content_width { avail.width } else { w }) - pad.horizontal_sum()).max(0.0),
                ((if content_height { avail.height } else { h }) - pad.vertical_sum()).max(0.0),
            );
            let (dw, dh) = self.measure_dock(&children, dstyle, inner_avail, ctx);
            if content_width && intrinsic.is_none() {
                w = dw + pad.horizontal_sum();
            }
            if content_height && intrinsic.is_none() {
                h = dh + pad.vertical_sum();
            }
        }

        if let Some(wstyle) = wrap
            && !children.is_empty()
            && !(intrinsic.is_some() && !content_width && !content_height)
            && !(v.contain_size_erased() && !content_width && !content_height)
        {
            let pad = style.padding;
            let inner_avail = Size::new(
                ((if content_width { avail.width } else { w }) - pad.horizontal_sum()).max(0.0),
                ((if content_height { avail.height } else { h }) - pad.vertical_sum()).max(0.0),
            );
            let (ww, wh) = self.measure_wrap(el, &children, &wstyle, inner_avail, ctx);
            if content_width && intrinsic.is_none() {
                w = ww + pad.horizontal_sum();
            }
            if content_height && intrinsic.is_none() {
                h = wh + pad.vertical_sum();
            }
        }

        if let Some(mstyle) = masonry
            && !children.is_empty()
            && !(intrinsic.is_some() && !content_width && !content_height)
            && !(v.contain_size_erased() && !content_width && !content_height)
        {
            let pad = style.padding;
            let inner_avail = Size::new(
                ((if content_width { avail.width } else { w }) - pad.horizontal_sum()).max(0.0),
                ((if content_height { avail.height } else { h }) - pad.vertical_sum()).max(0.0),
            );
            let (mw, mh) =
                self.measure_masonry(&children, &mstyle, inner_avail, content_width, ctx);
            if content_width && intrinsic.is_none() {
                w = mw + pad.horizontal_sum();
            }
            if content_height && intrinsic.is_none() {
                h = mh + pad.vertical_sum();
            }
        }

        let (w, h) = apply_aspect(w, h);
        let size = clamp_to(style.clamp_size(Size::new(w, h)), constraints);
        let might_collapse = size.width <= 0.5 || size.height <= 0.5;
        if might_collapse
            && !v.is_leaf()
            && !children.is_empty()
            && (style.width.is_fit() || style.height.is_fit())
        {
            let mut fill_w = false;
            let mut fill_h = false;
            for child in &children {
                let child_style = self.child_layout_style(*child);
                fill_w |= child_style.width.is_fill();
                fill_h |= child_style.height.is_fill();
            }
            let collapsed_w =
                style.width.is_fit() && fill_w && size.width <= 0.5 && constraints.max.width > 1.0;
            let collapsed_h = style.height.is_fit()
                && fill_h
                && size.height <= 0.5
                && constraints.max.height > 1.0;
            if collapsed_w || collapsed_h {
                log::warn!(
                    "sequoia-view: composite `{}` collapsed to {size:?} while a body child \
                     requests fill; give the composite an explicit size or a `layout_style` \
                     using `Length::Fill(1.0)`",
                    v.type_name()
                );
            }
        }
        {
            let tick = self.inner.measure_clock.get().wrapping_add(1);
            self.inner.measure_clock.set(tick);
            let entry = MeasureEntry {
                constraints,
                style,
                container,
                grid,
                placements,
                dock,
                wrap,
                masonry,
                children_len: children.len(),
                size,
                last_use: tick,
            };
            let mut measures = self.inner.measures.borrow_mut();
            let entries = measure_slot_grow(&mut measures, el).entries_for(el);
            if let Some(slot) = entries.iter_mut().find(|e| e.constraints == constraints) {
                *slot = entry;
            } else {
                if entries.len() >= MAX_MEASURE_VARIANTS {
                    // Evict the least recently used variant, not the oldest.
                    if let Some((idx, _)) =
                        entries.iter().enumerate().min_by_key(|(_, e)| e.last_use)
                    {
                        entries.swap_remove(idx);
                    }
                }
                entries.push(entry);
            }
        }
        size
    }

    fn measure_children(
        &self,
        el: ElementId,
        children: &[ElementId],
        cstyle: &ContainerStyle,
        inner_avail: Size,
        flex: &[f32],
        ctx: &mut LayoutCtx,
        need_cross: bool,
    ) -> (f32, f32) {
        let (avail_main, avail_cross) = match cstyle.axis {
            Axis::Horizontal => (inner_avail.width, inner_avail.height),
            Axis::Vertical => (inner_avail.height, inner_avail.width),
        };

        if cstyle.wrap {
            let mut all_styles: Vec<LayoutStyle> = Vec::with_capacity(children.len());
            let mut flow: Vec<(usize, ElementId)> = Vec::with_capacity(children.len());
            for (i, &c) in children.iter().enumerate() {
                let cs = self.child_layout_style(c);
                all_styles.push(cs);
                if !cs.is_absolute() {
                    flow.push((i, c));
                }
            }
            if flow.is_empty() {
                return (0.0, 0.0);
            }
            return self.measure_children_wrapped(
                el,
                children,
                all_styles,
                &flow,
                cstyle,
                inner_avail,
                flex,
                ctx,
                need_cross,
            );
        }

        // A bounded main axis means the caller already fixed the visible
        // extent (the window or a clipped container). Rows past that extent
        // cannot be seen, so measuring them would shape text and allocate
        // vectors for nothing. An unbounded axis keeps the full pass: a
        // scroll view relies on the content size it gets from here.
        let cull = Self::can_cull_main_axis(avail_main);
        let capacity = children.len().min(256);
        let mut bases = Vec::with_capacity(capacity);
        let mut crosses = Vec::with_capacity(if need_cross { capacity } else { 0 });
        let mut items = Vec::with_capacity(capacity);
        let mut child_styles = Vec::with_capacity(capacity);
        let mut ids = Vec::with_capacity(capacity);
        let mut used_outer = 0.0_f32;
        let mut shrinkable = false;
        // Scratch for arrange: every child's style (absolute included) plus
        // the flow infos gathered below.
        let mut all_styles: Vec<LayoutStyle> = Vec::with_capacity(children.len());
        let mut infos: Vec<FlexInfo> = Vec::with_capacity(capacity);
        let mut cut: Option<usize> = None;

        for (orig_i, &child) in children.iter().enumerate() {
            let cs = self.child_layout_style(child);
            all_styles.push(cs);
            if cs.is_absolute() {
                continue;
            }
            let extra = flex.get(orig_i).copied().unwrap_or(0.0);
            let (base, grow, shrink, cross, mn, mx) = self.child_layout_info_full(
                child,
                &cs,
                cstyle,
                avail_main,
                avail_cross,
                extra,
                ctx,
            );
            let fixed = Self::cullable_main(&cs, cstyle.axis, base, mn);
            shrinkable |= !fixed;
            if !bases.is_empty() {
                used_outer += cstyle.gap;
            }
            used_outer += base;
            bases.push(base);
            ids.push(child);
            if need_cross {
                crosses.push(cross);
            }
            items.push(FlexItem::new(base, grow, shrink, mn, mx));
            child_styles.push(cs);
            infos.push(FlexInfo {
                child,
                orig: orig_i,
                base,
                grow,
                shrink,
                cross,
                min: mn,
                max: mx,
                cs,
            });
            if cull && !shrinkable && used_outer > avail_main && fixed {
                cut = Some(orig_i + 1);
                break;
            }
        }
        self.inner.layout_scratch.borrow_mut().insert(
            el,
            LayoutScratch::Flex(FlexScratch {
                epoch: self.inner.layout_epoch.get(),
                axis: cstyle.axis,
                wrap: false,
                avail_main,
                avail_cross,
                children: children.to_vec(),
                styles: all_styles,
                infos,
                cut,
            }),
        );
        if bases.is_empty() {
            return (0.0, 0.0);
        }
        let gaps = Self::main_gap_specs(&child_styles, cstyle.axis, cstyle.gap, avail_main);
        let resolved_gaps = Self::distribute_main(&items, &mut bases, &gaps, avail_main);

        if need_cross && avail_main.is_finite() {
            for (k, &child) in ids.iter().enumerate() {
                if self.subtree_has_wrap_axis(child, cstyle.axis) {
                    crosses[k] = self.constrained_cross(
                        child,
                        &child_styles[k],
                        cstyle.axis,
                        bases[k],
                        avail_cross,
                        ctx,
                    );
                }
            }
        }

        let total_main = bases.iter().sum::<f32>() + resolved_gaps.iter().sum::<f32>();
        let cross_max = if need_cross {
            crosses.iter().cloned().fold(0.0_f32, f32::max)
        } else {
            0.0
        };
        (total_main, cross_max)
    }

    fn measure_children_wrapped(
        &self,
        el: ElementId,
        children: &[ElementId],
        all_styles: Vec<LayoutStyle>,
        flow: &[(usize, ElementId)],
        cstyle: &ContainerStyle,
        inner_avail: Size,
        flex: &[f32],
        ctx: &mut LayoutCtx,
        need_cross: bool,
    ) -> (f32, f32) {
        let (avail_main, avail_cross) = match cstyle.axis {
            Axis::Horizontal => (inner_avail.width, inner_avail.height),
            Axis::Vertical => (inner_avail.height, inner_avail.width),
        };

        let mut mains = Vec::with_capacity(flow.len());
        let mut crosses = Vec::with_capacity(flow.len());
        let mut grows = Vec::with_capacity(flow.len());
        let mut shrinks = Vec::with_capacity(flow.len());
        let mut mins = Vec::with_capacity(flow.len());
        let mut maxs = Vec::with_capacity(flow.len());
        let mut infos: Vec<FlexInfo> = Vec::with_capacity(flow.len());
        for &(orig_i, child) in flow {
            let extra = flex.get(orig_i).copied().unwrap_or(0.0);
            // Fetched once by the caller while building the flow list.
            let cs = all_styles[orig_i];
            let (base, grow, shrink, cross, mn, mx) = self.child_layout_info_full(
                child,
                &cs,
                cstyle,
                avail_main,
                avail_cross,
                extra,
                ctx,
            );
            mains.push(base);
            crosses.push(cross);
            grows.push(grow);
            shrinks.push(shrink);
            mins.push(mn);
            maxs.push(mx);
            infos.push(FlexInfo {
                child,
                orig: orig_i,
                base,
                grow,
                shrink,
                cross,
                min: mn,
                max: mx,
                cs,
            });
        }
        self.inner.layout_scratch.borrow_mut().insert(
            el,
            LayoutScratch::Flex(FlexScratch {
                epoch: self.inner.layout_epoch.get(),
                axis: cstyle.axis,
                wrap: true,
                avail_main,
                avail_cross,
                children: children.to_vec(),
                styles: all_styles,
                infos,
                cut: None,
            }),
        );
        let lines = wrap_lines(&mains, avail_main, cstyle.gap);
        if lines.is_empty() {
            return (0.0, 0.0);
        }
        let mut main_max = 0.0f32;
        let mut cross_total = 0.0f32;
        for (li, &(s, e)) in lines.iter().enumerate() {
            let mut line_sizes = mains[s..e].to_vec();
            let items: Vec<FlexItem> = (s..e)
                .map(|i| FlexItem::new(mains[i], grows[i], shrinks[i], mins[i], maxs[i]))
                .collect();
            let line_gaps = cstyle.main_gaps_total(e - s);
            distribute_flex(&items, &mut line_sizes, line_gaps, avail_main);
            let used: f32 = line_sizes.iter().sum::<f32>() + line_gaps;
            main_max = main_max.max(used);
            if need_cross {
                let line_cross = crosses[s..e].iter().cloned().fold(0.0f32, f32::max);
                if li > 0 {
                    cross_total += cstyle.cross_gap;
                }
                cross_total += line_cross;
            }
        }

        (main_max.max(0.0), cross_total.max(0.0))
    }

    /// Cached [`WrapSlot`] lookup for one subtree-scan flavour (`0`/`1` =
    /// wrap axis, `2` = redistributes) in the current layout pass.
    fn wrap_cached(&self, el: ElementId, axis_u8: u8) -> Option<bool> {
        let cache = self.inner.wrap_cache.borrow();
        let slot = cache.get(el.index as usize)?;
        if slot.generation != el.generation || slot.stamp != self.inner.layout_pass.get() {
            return None;
        }
        match slot.vals[axis_u8 as usize] {
            -1 => None,
            0 => Some(false),
            _ => Some(true),
        }
    }

    fn wrap_store(&self, el: ElementId, axis_u8: u8, found: bool) {
        let pass = self.inner.layout_pass.get();
        let mut cache = self.inner.wrap_cache.borrow_mut();
        let idx = el.index as usize;
        if cache.len() <= idx {
            cache.resize_with(idx + 1, WrapSlot::default);
        }
        let slot = &mut cache[idx];
        if slot.generation != el.generation || slot.stamp != pass {
            *slot = WrapSlot {
                generation: el.generation,
                stamp: pass,
                vals: [-1; 3],
            };
        }
        slot.vals[axis_u8 as usize] = found as i8;
    }

    /// Whether every child is clean (no pending rebuild) and still
    /// resolves to the style captured in a scratch entry. This is the
    /// per-child half of scratch validation; epoch + available size +
    /// children snapshot are checked by the callers under the scratch
    /// borrow, before anything user-written runs.
    fn children_styles_clean(&self, children: &[ElementId], styles: &[LayoutStyle]) -> bool {
        if children.len() != styles.len() {
            return false;
        }
        for (&child, &stored) in children.iter().zip(styles) {
            let clean = self
                .inner
                .arena
                .borrow()
                .get(child)
                .map(|e| e.dirty.is_empty())
                .unwrap_or(false);
            if !clean || self.child_layout_style(child) != stored {
                return false;
            }
        }
        true
    }

    fn flex_scratch(
        &self,
        el: ElementId,
        children: &[ElementId],
        axis: Axis,
        wrap: bool,
        avail_main: f32,
        avail_cross: f32,
    ) -> Option<(Vec<FlexInfo>, Option<usize>)> {
        let (infos, cut, styles) = {
            let scratch = self.inner.layout_scratch.borrow();
            let LayoutScratch::Flex(f) = scratch.get(&el)? else {
                return None;
            };
            if f.epoch != self.inner.layout_epoch.get()
                || f.axis != axis
                || f.wrap != wrap
                || f.avail_main != avail_main
                || f.avail_cross != avail_cross
                || f.children.as_slice() != children
            {
                return None;
            }
            (f.infos.clone(), f.cut, f.styles.clone())
        };
        if !self.children_styles_clean(children, &styles) {
            return None;
        }
        Some((infos, cut))
    }

    fn grid_scratch(
        &self,
        el: ElementId,
        children: &[ElementId],
        avail: Size,
    ) -> Option<GridScratch> {
        let found = {
            let scratch = self.inner.layout_scratch.borrow();
            let LayoutScratch::Grid(g) = scratch.get(&el)? else {
                return None;
            };
            if g.epoch != self.inner.layout_epoch.get()
                || g.avail != avail
                || g.children.as_slice() != children
            {
                return None;
            }
            g.clone()
        };
        if !self.children_styles_clean(children, &found.styles) {
            return None;
        }
        Some(found)
    }

    fn wrap_scratch(
        &self,
        el: ElementId,
        children: &[ElementId],
        axis: Axis,
        avail_main: f32,
    ) -> Option<WrapScratch> {
        let found = {
            let scratch = self.inner.layout_scratch.borrow();
            let LayoutScratch::Wrap(w) = scratch.get(&el)? else {
                return None;
            };
            if w.epoch != self.inner.layout_epoch.get()
                || w.axis != axis
                || w.avail_main != avail_main
                || w.children.as_slice() != children
            {
                return None;
            }
            w.clone()
        };
        if !self.children_styles_clean(children, &found.styles) {
            return None;
        }
        Some(found)
    }

    fn subtree_has_wrap_axis(&self, root: ElementId, axis: Axis) -> bool {
        let axis_u8 = match axis {
            Axis::Horizontal => 0,
            Axis::Vertical => 1,
        };
        if let Some(hit) = self.wrap_cached(root, axis_u8) {
            return hit;
        }
        // Lazily seeded stack: a childless element (the bulk of a long list)
        // never allocates a `Vec`; the walk itself is unchanged.
        let mut stack: Vec<ElementId> = Vec::new();
        let mut next = Some(root);
        let mut found = false;
        while let Some(id) = next.take().or_else(|| stack.pop()) {
            if let Some(v) = self.view_rc(id) {
                let grid = v.grid();
                let dock = if grid.is_some() { None } else { v.dock() };
                let wrap = if grid.is_some() || dock.is_some() {
                    None
                } else {
                    v.wrap()
                };
                if let Some(w) = wrap
                    && w.axis == axis
                {
                    found = true;
                    break;
                }
                if axis == Axis::Horizontal
                    && wrap.is_none()
                    && dock.is_none()
                    && grid.is_none()
                    && v.masonry().is_some()
                {
                    found = true;
                    break;
                }
            }
            {
                let arena = self.inner.arena.borrow();
                if let Some(e) = arena.get(id) {
                    stack.extend(e.children.iter().copied());
                }
            }
        }
        self.wrap_store(root, axis_u8, found);
        found
    }

    fn subtree_redistributes(&self, root: ElementId) -> bool {
        if let Some(hit) = self.wrap_cached(root, 2) {
            return hit;
        }
        // Lazily seeded stack: a childless element (the bulk of a long list)
        // never allocates a `Vec`; the walk itself is unchanged.
        let mut stack: Vec<ElementId> = Vec::new();
        let mut next = Some(root);
        let mut found = false;
        while let Some(id) = next.take().or_else(|| stack.pop()) {
            let Some(v) = self.view_rc(id) else {
                continue;
            };
            if v.flex_weights().is_some_and(|w| w.iter().any(|f| *f > 0.0)) {
                found = true;
                break;
            }
            let cs = self.child_layout_style(id);
            if cs.flex_weight() > 0.0
                || matches!(cs.width, Length::Fill(_))
                || matches!(cs.height, Length::Fill(_))
            {
                found = true;
                break;
            }
            {
                let arena = self.inner.arena.borrow();
                if let Some(e) = arena.get(id) {
                    stack.extend(e.children.iter().copied());
                }
            }
        }
        self.wrap_store(root, 2, found);
        found
    }

    fn constrained_cross(
        &self,
        child: ElementId,
        cs: &LayoutStyle,
        container_axis: Axis,
        allocated_main: f32,
        avail_cross: f32,
        ctx: &mut LayoutCtx,
    ) -> f32 {
        if !self.has_view(child) {
            return 0.0;
        }

        let margin_main = cs.margin_main(container_axis);
        let allocated = (allocated_main - margin_main).max(0.0);
        let max = match container_axis {
            Axis::Horizontal => Size::new(allocated, avail_cross),
            Axis::Vertical => Size::new(avail_cross, allocated),
        };
        let m = self.measure(
            child,
            Constraints {
                min: Size::ZERO,
                max,
            },
            ctx,
        );
        let cross_margin = cs.margin_cross(container_axis);
        match container_axis {
            Axis::Horizontal => {
                cs.clamp_height(resolve_cross(cs.height, m.height, avail_cross))
                    .max(0.0)
                    + cross_margin
            }
            Axis::Vertical => {
                cs.clamp_width(resolve_cross(cs.width, m.width, avail_cross))
                    .max(0.0)
                    + cross_margin
            }
        }
    }

    fn child_limits_full(cs: &LayoutStyle, axis: Axis) -> (f32, f32, f32, f32, f32) {
        let cs = *cs;
        let margin_main = cs.margin_main(axis);
        let margin_cross = cs.margin_cross(axis);
        let px_floor_main = match axis {
            Axis::Horizontal => match cs.width {
                Length::Px(w) => w.max(0.0),
                _ => 0.0,
            },
            Axis::Vertical => match cs.height {
                Length::Px(h) => h.max(0.0),
                _ => 0.0,
            },
        };
        let px_floor_cross = match axis {
            Axis::Horizontal => match cs.height {
                Length::Px(h) => h.max(0.0),
                _ => 0.0,
            },
            Axis::Vertical => match cs.width {
                Length::Px(w) => w.max(0.0),
                _ => 0.0,
            },
        };
        let (min_c, max_c) = match axis {
            Axis::Horizontal => (cs.min_height, cs.max_height),
            Axis::Vertical => (cs.min_width, cs.max_width),
        };
        let min_c = {
            let m = if min_c.is_finite() {
                min_c.max(0.0)
            } else {
                0.0
            };
            m.max(px_floor_cross)
        };
        let max_c = if max_c.is_nan() {
            f32::INFINITY
        } else if max_c.is_infinite() {
            if max_c > 0.0 { f32::INFINITY } else { 0.0 }
        } else {
            max_c.max(0.0)
        };
        (
            cs.min_main(axis).max(px_floor_main) + margin_main,
            cs.max_main(axis) + margin_main,
            min_c + margin_cross,
            max_c + margin_cross,
            cs.flex_shrink_weight(),
        )
    }

    fn child_layout_info_full(
        &self,
        child: ElementId,
        cs: &LayoutStyle,
        cstyle: &ContainerStyle,
        avail_main: f32,
        avail_cross: f32,
        flex_extra: f32,
        ctx: &mut LayoutCtx,
    ) -> (f32, f32, f32, f32, f32, f32) {
        if !self.has_view(child) {
            return (0.0, 0.0, 1.0, 0.0, 0.0, f32::INFINITY);
        }
        let cs = *cs;
        let (main_len, cross_len) = match cstyle.axis {
            Axis::Horizontal => (cs.width, cs.height),
            Axis::Vertical => (cs.height, cs.width),
        };

        let (child_max_w, child_max_h) = match cstyle.axis {
            Axis::Horizontal => (f32::INFINITY, avail_cross),
            Axis::Vertical => (avail_cross, f32::INFINITY),
        };
        let m = self.measure(
            child,
            Constraints {
                min: Size::ZERO,
                max: Size::new(child_max_w, child_max_h),
            },
            ctx,
        );
        let (main_intrinsic, cross_intrinsic) = match cstyle.axis {
            Axis::Horizontal => (m.width, m.height),
            Axis::Vertical => (m.height, m.width),
        };

        let (mut base, fill_grow) = resolve_main(main_len, main_intrinsic, avail_main);

        let (basis_base, basis_grow) =
            resolve_flex_basis(cs.flex_basis, (base, fill_grow), main_intrinsic, avail_main);
        base = basis_base;
        let mut grow_basis = fill_grow.max(basis_grow);
        let mut cross = resolve_cross(cross_len, cross_intrinsic, avail_cross);

        if matches!(cross_len, Length::Fit) && !self.subtree_redistributes(child) {
            let m_true = self.measure(
                child,
                Constraints {
                    min: Size::ZERO,
                    max: Size::new(f32::INFINITY, f32::INFINITY),
                },
                ctx,
            );
            let true_main_intrinsic = match cstyle.axis {
                Axis::Horizontal => m_true.width,
                Axis::Vertical => m_true.height,
            };
            let true_cross_intrinsic = match cstyle.axis {
                Axis::Horizontal => m_true.height,
                Axis::Vertical => m_true.width,
            };
            // Content that grows on the main axis when the cross axis is
            // constrained has reflowed (auto-wrapped text). Its unconstrained
            // cross size is not a meaningful minimum, or wrapping could never
            // take effect.
            if main_intrinsic <= true_main_intrinsic + 0.01 {
                cross = cross.max(resolve_cross(cross_len, true_cross_intrinsic, avail_cross));
            }
        }

        let main_auto =
            matches!(main_len, Length::Fit) || (main_len.is_fill() && !avail_main.is_finite());
        let cross_auto =
            matches!(cross_len, Length::Fit) || (cross_len.is_fill() && !avail_cross.is_finite());

        let (bw, bh) = match cstyle.axis {
            Axis::Horizontal => cs.apply_aspect(base, cross, main_auto, cross_auto),
            Axis::Vertical => {
                let (h, w) = (base, cross);
                let (w2, h2) = cs.apply_aspect(w, h, cross_auto, main_auto);
                (h2, w2)
            }
        };
        base = bw;
        cross = bh;

        let extra = if flex_extra.is_finite() && flex_extra > 0.0 {
            flex_extra
        } else {
            0.0
        };
        let grow = grow_basis.max(cs.flex_weight()).max(extra);
        grow_basis = grow;
        let shrink = cs.flex_shrink_weight();

        let (mut mn, mx, _, _, _) = Self::child_limits_full(&cs, cstyle.axis);
        let margin_main = cs.margin_main(cstyle.axis);
        let margin_cross = cs.margin_cross(cstyle.axis);
        let (base, cross) = match cstyle.axis {
            Axis::Horizontal => (
                cs.clamp_width(base).max(0.0) + margin_main,
                cs.clamp_height(cross).max(0.0) + margin_cross,
            ),
            Axis::Vertical => (
                cs.clamp_height(base).max(0.0) + margin_main,
                cs.clamp_width(cross).max(0.0) + margin_cross,
            ),
        };

        if grow <= 0.0 && matches!(main_len, Length::Fit) {
            mn = mn.max(base);
        }
        let _ = grow_basis;
        (base.max(0.0), grow, shrink, cross.max(0.0), mn, mx)
    }

    fn child_grid_placement(&self, child: ElementId) -> GridPlacement {
        self.view_rc(child)
            .and_then(|v| v.grid_placement())
            .unwrap_or(GridPlacement::AUTO)
    }

    fn grid_cells(
        &self,
        children: &[ElementId],
        grid: &GridStyle,
        placements: &[GridPlacement],
    ) -> Vec<(usize, usize, usize, usize)> {
        let ncols = grid.columns.len().max(1);
        let mut cells = Vec::with_capacity(children.len());
        let mut occupied: Vec<Vec<bool>> = Vec::new();
        let ensure_row = |occupied: &mut Vec<Vec<bool>>, r: usize| {
            while occupied.len() <= r {
                occupied.push(vec![false; ncols]);
            }
        };
        let mut cursor = (0usize, 0usize);
        for (idx, &child) in children.iter().enumerate() {
            if self.child_layout_style(child).is_absolute() {
                cells.push((0, 0, 0, 0));
                continue;
            }
            let p = placements
                .get(idx)
                .copied()
                .filter(|p| !p.is_auto())
                .or_else(|| Some(self.child_grid_placement(child)))
                .unwrap_or(GridPlacement::AUTO);
            let cs = p.col_span.max(1).min(ncols);
            let rs = p.row_span.max(1);
            if let (Some(c), Some(r)) = (p.column, p.row) {
                let c = c.min(ncols.saturating_sub(1));
                ensure_row(&mut occupied, r + rs - 1);
                for row in occupied.iter_mut().skip(r).take(rs) {
                    for cell in row.iter_mut().take((c + cs).min(ncols)).skip(c) {
                        *cell = true;
                    }
                }
                cells.push((c, r, cs, rs));
                continue;
            }

            match grid.auto_flow {
                sequoia_layout::GridFlow::Row => {
                    let (mut c, mut r) = cursor;
                    loop {
                        ensure_row(&mut occupied, r + rs - 1);

                        let mut placed: Option<usize> = None;
                        let start_c = if r == cursor.1 { c } else { 0 };
                        for cc in start_c..ncols {
                            if cc + cs > ncols {
                                break;
                            }
                            let free =
                                (cc..cc + cs).all(|x| (r..r + rs).all(|rr| !occupied[rr][x]));
                            if free {
                                placed = Some(cc);
                                break;
                            }
                        }
                        if let Some(cc) = placed {
                            for row in occupied.iter_mut().skip(r).take(rs) {
                                for cell in row.iter_mut().skip(cc).take(cs) {
                                    *cell = true;
                                }
                            }
                            cells.push((cc, r, cs, rs));
                            cursor = (cc + cs, r);
                            if cursor.0 >= ncols {
                                cursor = (0, r + 1);
                            }
                            break;
                        }

                        c = 0;
                        r += 1;
                    }
                }
                sequoia_layout::GridFlow::Column => {
                    let idx = cells.iter().filter(|(_, _, cs, _)| *cs > 0).count();
                    let nrows_est = children.len().div_ceil(ncols).max(1);
                    let col = (idx / nrows_est) % ncols;
                    let row = idx % nrows_est;
                    ensure_row(&mut occupied, row + rs - 1);
                    cells.push((col.min(ncols - 1), row, cs, rs));
                }
            }
        }
        cells
    }

    fn track_cap(&self, track: Option<&Track>, avail: f32) -> f32 {
        match track {
            Some(Track::Px(v)) => v.max(0.0),
            Some(Track::Percent(p)) if avail.is_finite() && p.is_finite() => {
                (avail * p / 100.0).max(0.0)
            }
            Some(Track::MinMax { max, .. }) => self.track_cap(Some(max), avail),
            _ => f32::INFINITY,
        }
    }

    fn grid_content_sizes(
        &self,
        children: &[ElementId],
        grid: &GridStyle,
        placements: &[GridPlacement],
        inner_avail: Size,
        ctx: &mut LayoutCtx,
    ) -> (
        Vec<f32>,
        Vec<f32>,
        Vec<(usize, usize, usize, usize)>,
        usize,
        Vec<Option<Size>>,
        Vec<LayoutStyle>,
    ) {
        let ncols = grid.columns.len().max(1);
        let cells = self.grid_cells(children, grid, placements);
        let nrows_needed = cells
            .iter()
            .map(|(_, r, _, rs)| if *rs > 0 { r + rs } else { 0 })
            .max()
            .unwrap_or(0)
            .max(grid.rows.len())
            .max(1);

        let mut content_col = vec![0.0_f32; ncols];
        let mut content_row = vec![0.0_f32; nrows_needed];

        let tracks_fixed = grid.columns.iter().all(|t| {
            matches!(
                t,
                sequoia_layout::Track::Px(_)
                    | sequoia_layout::Track::Percent(_)
                    | sequoia_layout::Track::Fill(_)
            )
        }) && grid.rows.len() >= nrows_needed
            && grid.rows.iter().all(|t| {
                matches!(
                    t,
                    sequoia_layout::Track::Px(_)
                        | sequoia_layout::Track::Percent(_)
                        | sequoia_layout::Track::Fill(_)
                )
            });
        if tracks_fixed && inner_avail.width.is_finite() && inner_avail.height.is_finite() {
            // Styles are still collected: they are the scratch snapshot
            // arrange validates against.
            let styles: Vec<LayoutStyle> = children
                .iter()
                .map(|&c| self.child_layout_style(c))
                .collect();
            return (
                content_col,
                content_row,
                cells,
                nrows_needed,
                vec![None; children.len()],
                styles,
            );
        }

        let mut child_sizes: Vec<Option<Size>> = vec![None; children.len()];
        let mut styles: Vec<LayoutStyle> = Vec::with_capacity(children.len());
        for (i, &child) in children.iter().enumerate() {
            let style = self.child_layout_style(child);
            styles.push(style);
            let (col, row, cs, _rs) = cells[i];
            if cs == 0 {
                continue;
            }
            let col_fixed = matches!(
                grid.columns.get(col),
                Some(sequoia_layout::Track::Px(_)) | Some(sequoia_layout::Track::Percent(_))
            );
            let row_fixed = matches!(
                grid.rows.get(row),
                Some(sequoia_layout::Track::Px(_)) | Some(sequoia_layout::Track::Percent(_))
            );
            if col_fixed && row_fixed {
                continue;
            }
            let col_max = self.track_cap(grid.columns.get(col), inner_avail.width);
            let m = self.measure(
                child,
                Constraints {
                    min: Size::ZERO,
                    max: Size::new(col_max, f32::INFINITY),
                },
                ctx,
            );

            child_sizes[i] = Some(m);
            let outer = style.outer_size(m);
            content_col[col] = content_col[col].max(outer.width);
            if row < content_row.len() {
                content_row[row] = content_row[row].max(outer.height);
            }
        }

        (
            content_col,
            content_row,
            cells,
            nrows_needed,
            child_sizes,
            styles,
        )
    }

    fn grid_rows(grid: &GridStyle, nrows_needed: usize) -> Vec<Track> {
        let mut rows: Vec<Track> = grid.rows.clone();
        rows.resize(nrows_needed, Track::Fit);
        rows
    }

    fn measure_grid(
        &self,
        el: ElementId,
        children: &[ElementId],
        grid: &GridStyle,
        placements: &[GridPlacement],
        inner_avail: Size,
        ctx: &mut LayoutCtx,
    ) -> (f32, f32) {
        let (content_col, content_row, cells, nrows_needed, child_sizes, styles) =
            self.grid_content_sizes(children, grid, placements, inner_avail, ctx);
        let widths = resolve_tracks(
            &grid.columns,
            &content_col,
            inner_avail.width,
            grid.column_gap,
        );
        let rows = Self::grid_rows(grid, nrows_needed);
        let heights = resolve_tracks(&rows, &content_row, inner_avail.height, grid.row_gap);

        let gaps_x = grid.column_gap * widths.len().saturating_sub(1) as f32;
        let gaps_y = grid.row_gap * heights.len().saturating_sub(1) as f32;
        let total = (
            widths.iter().sum::<f32>() + gaps_x,
            heights.iter().sum::<f32>() + gaps_y,
        );
        let xs = track_offsets(&widths, grid.column_gap);
        let ys = track_offsets(&heights, grid.row_gap);
        self.inner.layout_scratch.borrow_mut().insert(
            el,
            LayoutScratch::Grid(GridScratch {
                epoch: self.inner.layout_epoch.get(),
                avail: inner_avail,
                children: children.to_vec(),
                styles,
                cells,
                child_sizes,
                widths,
                heights,
                xs,
                ys,
            }),
        );
        total
    }

    fn measure_wrap(
        &self,
        el: ElementId,
        children: &[ElementId],
        wstyle: &WrapStyle,
        inner_avail: Size,
        ctx: &mut LayoutCtx,
    ) -> (f32, f32) {
        let avail_main = match wstyle.axis {
            Axis::Horizontal => inner_avail.width,
            Axis::Vertical => inner_avail.height,
        };
        let (mains, crosses, ids, styles) = self.wrap_child_sizes(children, wstyle, ctx);
        let lines = wstyle.lines(&mains, avail_main);

        let mut main_max = 0.0_f32;
        let mut cross_total = 0.0_f32;
        for (line_idx, &(start, end)) in lines.iter().enumerate() {
            let mut used = 0.0_f32;
            let mut line_cross = 0.0_f32;
            for i in start..end {
                if i > start {
                    used += wstyle.main_gap();
                }
                used += mains[i];
                line_cross = line_cross.max(crosses[i]);
            }
            main_max = main_max.max(used);
            if line_idx > 0 {
                cross_total += wstyle.cross_gap();
            }
            cross_total += line_cross;
        }

        let total = match wstyle.axis {
            Axis::Horizontal => (main_max, cross_total),
            Axis::Vertical => (cross_total, main_max),
        };
        self.inner.layout_scratch.borrow_mut().insert(
            el,
            LayoutScratch::Wrap(WrapScratch {
                epoch: self.inner.layout_epoch.get(),
                axis: wstyle.axis,
                avail_main,
                children: children.to_vec(),
                styles,
                mains,
                crosses,
                ids,
                lines,
            }),
        );
        total
    }

    fn measure_masonry(
        &self,
        children: &[ElementId],
        mstyle: &MasonryStyle,
        inner_avail: Size,
        content_width: bool,
        ctx: &mut LayoutCtx,
    ) -> (f32, f32) {
        let flow: Vec<ElementId> = children
            .iter()
            .copied()
            .filter(|c| !self.child_layout_style(*c).is_absolute())
            .collect();
        if flow.is_empty() {
            return (0.0, 0.0);
        }

        let columns = mstyle.columns.max(1);
        let column_gap = sanitize_gap(mstyle.column_gap);
        let row_gap = sanitize_gap(mstyle.row_gap);

        let column_width = if content_width || !inner_avail.width.is_finite() {
            flow.iter()
                .map(|&child| {
                    let m = self.measure(
                        child,
                        Constraints {
                            min: Size::ZERO,
                            max: Size::new(f32::INFINITY, f32::INFINITY),
                        },
                        ctx,
                    );
                    let cs = self.child_layout_style(child);
                    (m.width + cs.margin.horizontal_sum()).max(0.0)
                })
                .fold(0.0_f32, f32::max)
        } else {
            masonry_column_width(inner_avail.width, columns, column_gap)
        };

        let mut heights = Vec::with_capacity(flow.len());
        for child in flow {
            let cs = self.child_layout_style(child);
            let max_width = (column_width - cs.margin.horizontal_sum()).max(0.0);
            let m = self.measure(
                child,
                Constraints {
                    min: Size::ZERO,
                    max: Size::new(max_width, f32::INFINITY),
                },
                ctx,
            );
            heights.push((m.height + cs.margin.vertical_sum()).max(0.0));
        }

        let (_, height) = masonry_assign(&heights, columns, row_gap);
        let width = column_width * columns as f32 + column_gap * columns.saturating_sub(1) as f32;
        (width.max(0.0), height.max(0.0))
    }

    fn wrap_child_sizes(
        &self,
        children: &[ElementId],
        wstyle: &WrapStyle,
        ctx: &mut LayoutCtx,
    ) -> (Vec<f32>, Vec<f32>, Vec<ElementId>, Vec<LayoutStyle>) {
        let mut mains = Vec::with_capacity(children.len());
        let mut crosses = Vec::with_capacity(children.len());
        let mut ids = Vec::with_capacity(children.len());
        let mut styles: Vec<LayoutStyle> = Vec::with_capacity(children.len());
        for &child in children {
            let cs = self.child_layout_style(child);
            styles.push(cs);
            if cs.is_absolute() {
                continue;
            }
            let m = self.measure(
                child,
                Constraints {
                    min: Size::ZERO,
                    max: Size::new(f32::INFINITY, f32::INFINITY),
                },
                ctx,
            );
            let (main, cross) = match wstyle.axis {
                Axis::Horizontal => (
                    m.width + cs.margin.horizontal_sum(),
                    m.height + cs.margin.vertical_sum(),
                ),
                Axis::Vertical => (
                    m.height + cs.margin.vertical_sum(),
                    m.width + cs.margin.horizontal_sum(),
                ),
            };
            mains.push(main.max(0.0));
            crosses.push(cross.max(0.0));
            ids.push(child);
        }
        (mains, crosses, ids, styles)
    }

    fn arrange(&self, el: ElementId, rect: Rect, ctx: &mut LayoutCtx) {
        let rect = self.mirrored_placement(rect);
        if std::panic::catch_unwind(AssertUnwindSafe(|| self.arrange_inner(el, rect, ctx))).is_err()
        {
            let type_name = self.type_name_of(el).unwrap_or_else(|| "?".into());
            self.record_error(el, type_name, "arrange panicked".to_string());
        }
    }

    /// Mirrors a child rectangle inside the parent's content box when the
    /// active direction is RTL.
    ///
    /// Layout resolves every position left-to-right; mirroring the final
    /// rectangle is equivalent to reversing the flow order and swapping
    /// start/end margins, and it covers flex, wrap, grid, dock and absolute
    /// placement with one rule.
    fn mirrored_placement(&self, rect: Rect) -> Rect {
        if !self.inner.direction.get().is_rtl() {
            return rect;
        }
        let Some(frame) = self.inner.mirror_frame.get() else {
            return rect;
        };
        let offset = rect.left() - frame.left();
        Rect::from_xywh(
            frame.left() + (frame.size.width - offset - rect.size.width),
            rect.top(),
            rect.size.width,
            rect.size.height,
        )
    }

    fn arrange_inner(&self, el: ElementId, rect: Rect, ctx: &mut LayoutCtx) {
        if let Some(e) = self.inner.arena.borrow_mut().get_mut(el) {
            e.rect.set(rect);
            e.laid_out.set(true);
        }

        let style = self.child_layout_style(el);
        let outer = self.inner.direction.get();
        let direction = style.direction.unwrap_or(outer);
        self.inner.direction.set(direction);
        let mut padding = style.padding;
        if direction.is_rtl() {
            // Start/end padding follows the writing direction.
            std::mem::swap(&mut padding.left, &mut padding.right);
        }
        let content = Rect::from_xywh(
            rect.left() + padding.left,
            rect.top() + padding.top,
            (rect.size.width - padding.horizontal_sum()).max(0.0),
            (rect.size.height - padding.vertical_sum()).max(0.0),
        );
        let previous_frame = self.inner.mirror_frame.replace(Some(content));
        self.arrange_content(el, rect, content, ctx);
        self.inner.mirror_frame.set(previous_frame);
        self.inner.direction.set(outer);
        if let Some(e) = self.inner.arena.borrow().get(el) {
            e.direction.set(direction);
        }
    }

    fn arrange_content(&self, el: ElementId, rect: Rect, content: Rect, ctx: &mut LayoutCtx) {
        let Some(v) = self.view_rc(el) else { return };
        if v.arrange_override_erased(self, el, rect, ctx) {
            return;
        }
        // Childless elements (every leaf) have no content to arrange: each
        // layout-kind branch below no-ops on an empty child list, so skip
        // the five kind probes for the bulk of a tree.
        if self.children_len(el) == 0 {
            return;
        }

        if let Some(gstyle) = v.grid() {
            let children = self.children(el);
            if !children.is_empty() {
                let placements = v.grid_placements().unwrap_or_default();
                self.arrange_grid(el, &children, &gstyle, &placements, content, ctx);
            } else {
                for &child in &self.children(el) {
                    if self.child_layout_style(child).is_absolute() {
                        self.arrange_absolute(child, content, ctx);
                    }
                }
            }
            return;
        }

        if let Some(dstyle) = v.dock() {
            let children = self.children(el);
            if !children.is_empty() {
                self.arrange_dock(&children, &dstyle, content, ctx);
            }
            return;
        }

        if let Some(wstyle) = v.wrap() {
            let children = self.children(el);
            if !children.is_empty() {
                self.arrange_wrap(el, &children, &wstyle, content, ctx);
            }
            return;
        }

        if let Some(mstyle) = v.masonry() {
            let children = self.children(el);
            if !children.is_empty() {
                self.arrange_masonry(&children, &mstyle, content, ctx);
            }
            return;
        }

        if let Some(cstyle) = v.container() {
            let children = self.children(el);
            if !children.is_empty() {
                let flex = v.flex_weights().unwrap_or_default();
                self.arrange_children(el, &children, &cstyle, content, &flex, ctx);
                return;
            }
        }

        let children = self.children(el);
        if children.len() == 1 {
            let child = children[0];
            let cs = self.child_layout_style(child);
            if cs.is_absolute() {
                self.arrange_absolute(child, content, ctx);
                return;
            }
            let avail = Size::new(
                (content.size.width - cs.margin.horizontal_sum()).max(0.0),
                (content.size.height - cs.margin.vertical_sum()).max(0.0),
            );
            let m = self.measure(
                child,
                Constraints {
                    min: Size::ZERO,
                    max: avail,
                },
                ctx,
            );
            let (cw, ch) = match self.view_rc(child) {
                Some(_v) => {
                    let cs = self.child_layout_style(child);
                    let w_auto = matches!(cs.width, Length::Fit)
                        || (cs.width.is_fill() && !avail.width.is_finite());
                    let h_auto = matches!(cs.height, Length::Fit)
                        || (cs.height.is_fill() && !avail.height.is_finite());
                    let w = resolve_cross(cs.width, m.width, avail.width);
                    let h = resolve_cross(cs.height, m.height, avail.height);
                    let (w, h) = cs.apply_aspect(w, h, w_auto, h_auto);
                    (cs.clamp_width(w).max(0.0), cs.clamp_height(h).max(0.0))
                }
                None => (avail.width, avail.height),
            };
            self.arrange(
                child,
                Rect::from_xywh(
                    content.left() + cs.margin.left,
                    content.top() + cs.margin.top,
                    cw,
                    ch,
                ),
                ctx,
            );
        } else if children.len() > 1 {
            let flow: Vec<ElementId> = children
                .iter()
                .copied()
                .filter(|c| !self.child_layout_style(*c).is_absolute())
                .collect();
            if flow.len() == 1 {
                let child = flow[0];
                let cs = self.child_layout_style(child);
                let avail = Size::new(
                    (content.size.width - cs.margin.horizontal_sum()).max(0.0),
                    (content.size.height - cs.margin.vertical_sum()).max(0.0),
                );
                let m = self.measure(child, Constraints::loose(avail), ctx);
                let w = cs
                    .clamp_width(resolve_cross(cs.width, m.width, avail.width))
                    .max(0.0);
                let h = cs
                    .clamp_height(resolve_cross(cs.height, m.height, avail.height))
                    .max(0.0);
                self.arrange(
                    child,
                    Rect::from_xywh(
                        content.left() + cs.margin.left,
                        content.top() + cs.margin.top,
                        w,
                        h,
                    ),
                    ctx,
                );
            } else if !flow.is_empty() {
                let cs = ContainerStyle::new(Axis::Vertical, 0.0);
                self.arrange_children(el, &flow, &cs, content, &[], ctx);
            }
            for &child in &children {
                if self.child_layout_style(child).is_absolute() {
                    self.arrange_absolute(child, content, ctx);
                }
            }
        }
    }

    fn arrange_wrap(
        &self,
        el: ElementId,
        children: &[ElementId],
        wstyle: &WrapStyle,
        content: Rect,
        ctx: &mut LayoutCtx,
    ) {
        let avail_main = match wstyle.axis {
            Axis::Horizontal => content.size.width,
            Axis::Vertical => content.size.height,
        };
        let flow_styles: Option<Vec<LayoutStyle>>;
        let (mains, crosses, ids, lines) =
            if let Some(w) = self.wrap_scratch(el, children, wstyle.axis, avail_main) {
                // Flow styles in `ids` order, from the validated snapshot.
                flow_styles = Some(
                    w.styles
                        .iter()
                        .copied()
                        .filter(|cs| !cs.is_absolute())
                        .collect(),
                );
                (w.mains, w.crosses, w.ids, w.lines)
            } else {
                let (mains, crosses, ids, styles) = self.wrap_child_sizes(children, wstyle, ctx);
                flow_styles = Some(
                    styles
                        .iter()
                        .copied()
                        .filter(|cs| !cs.is_absolute())
                        .collect(),
                );
                let lines = wstyle.lines(&mains, avail_main);
                (mains, crosses, ids, lines)
            };
        let (main_gap, cross_gap) = (wstyle.main_gap(), wstyle.cross_gap());

        let mut cross_cursor = 0.0_f32;
        for (line_idx, &(start, end)) in lines.iter().enumerate() {
            let line_cross = crosses[start..end].iter().copied().fold(0.0_f32, f32::max);
            if line_idx > 0 {
                cross_cursor += cross_gap;
            }
            let mut main_cursor = 0.0_f32;
            for i in start..end {
                let child = ids[i];
                if i > start {
                    main_cursor += main_gap;
                }
                // Styles were fetched during the gather/scratch validation
                // above; reuse them in flow order.
                let cs = flow_styles
                    .as_ref()
                    .and_then(|styles| styles.get(i).copied())
                    .unwrap_or_else(|| self.child_layout_style(child));
                let (m_main_start, m_main_end, m_cross_start, m_cross_end) = match wstyle.axis {
                    Axis::Horizontal => (
                        cs.margin.left,
                        cs.margin.right,
                        cs.margin.top,
                        cs.margin.bottom,
                    ),
                    Axis::Vertical => (
                        cs.margin.top,
                        cs.margin.bottom,
                        cs.margin.left,
                        cs.margin.right,
                    ),
                };
                let main_outer = mains[i];
                let cross_outer = crosses[i];
                let main_inner = (main_outer - m_main_start - m_main_end).max(0.0);
                let mut cross_inner = (cross_outer - m_cross_start - m_cross_end).max(0.0);
                let cross_off = match wstyle.align {
                    Align::Start | Align::Stretch | Align::Baseline => 0.0,
                    Align::Center => ((line_cross - cross_outer) * 0.5).max(0.0),
                    Align::End => (line_cross - cross_outer).max(0.0),
                };
                if wstyle.align == Align::Stretch {
                    let cross_len = match wstyle.axis {
                        Axis::Horizontal => cs.height,
                        Axis::Vertical => cs.width,
                    };
                    if matches!(cross_len, Length::Fit) {
                        cross_inner = (line_cross - m_cross_start - m_cross_end).max(0.0);
                    }
                }
                let rect = match wstyle.axis {
                    Axis::Horizontal => Rect::from_xywh(
                        content.left() + main_cursor + m_main_start,
                        content.top() + cross_cursor + cross_off + m_cross_start,
                        main_inner,
                        cross_inner,
                    ),
                    Axis::Vertical => Rect::from_xywh(
                        content.left() + cross_cursor + cross_off + m_cross_start,
                        content.top() + main_cursor + m_main_start,
                        cross_inner,
                        main_inner,
                    ),
                };
                self.arrange(child, rect, ctx);
                main_cursor += main_outer;
            }
            cross_cursor += line_cross;
        }

        for &child in children {
            if self.child_layout_style(child).is_absolute() {
                self.arrange_absolute(child, content, ctx);
            }
        }
    }

    fn arrange_masonry(
        &self,
        children: &[ElementId],
        mstyle: &MasonryStyle,
        content: Rect,
        ctx: &mut LayoutCtx,
    ) {
        let flow: Vec<ElementId> = children
            .iter()
            .copied()
            .filter(|c| !self.child_layout_style(*c).is_absolute())
            .collect();
        let columns = mstyle.columns.max(1);
        let column_gap = sanitize_gap(mstyle.column_gap);
        let row_gap = sanitize_gap(mstyle.row_gap);

        let column_width = if content.size.width.is_finite() {
            masonry_column_width(content.size.width, columns, column_gap)
        } else {
            flow.iter()
                .map(|&child| {
                    let m = self.measure(
                        child,
                        Constraints {
                            min: Size::ZERO,
                            max: Size::new(f32::INFINITY, f32::INFINITY),
                        },
                        ctx,
                    );
                    let cs = self.child_layout_style(child);
                    (m.width + cs.margin.horizontal_sum()).max(0.0)
                })
                .fold(0.0_f32, f32::max)
        };

        let mut infos = Vec::with_capacity(flow.len());
        let mut heights = Vec::with_capacity(flow.len());
        for &child in &flow {
            let cs = self.child_layout_style(child);
            let max_width = (column_width - cs.margin.horizontal_sum()).max(0.0);
            let m = self.measure(
                child,
                Constraints {
                    min: Size::ZERO,
                    max: Size::new(max_width, f32::INFINITY),
                },
                ctx,
            );
            heights.push((m.height + cs.margin.vertical_sum()).max(0.0));
            infos.push((child, cs, m));
        }

        let (placements, _) = masonry_assign(&heights, columns, row_gap);
        for (i, (child, cs, m)) in infos.into_iter().enumerate() {
            let placement = placements.get(i).copied().unwrap_or_default();
            let avail_w = (column_width - cs.margin.horizontal_sum()).max(0.0);
            let align = cs.effective_align(mstyle.align);
            let mut w = cs
                .clamp_width(resolve_cross(cs.width, m.width, avail_w))
                .max(0.0);
            if align == Align::Stretch && matches!(cs.width, Length::Fit) {
                w = avail_w.min(cs.max_width).max(cs.min_width).max(0.0);
            }
            let h = cs.clamp_height(m.height).max(0.0);
            let ox = match align {
                Align::Start | Align::Stretch | Align::Baseline => 0.0,
                Align::Center => ((avail_w - w).max(0.0)) * 0.5,
                Align::End => (avail_w - w).max(0.0),
            };
            let column_x = content.left()
                + placement.column as f32 * (column_width + column_gap)
                + cs.margin.left
                + ox;
            let y = content.top() + placement.top + cs.margin.top;
            self.arrange(
                child,
                Rect::from_xywh(column_x, y, w.max(0.0), h.max(0.0)),
                ctx,
            );
        }

        for &child in children {
            if self.child_layout_style(child).is_absolute() {
                self.arrange_absolute(child, content, ctx);
            }
        }
    }

    fn arrange_children(
        &self,
        el: ElementId,
        children: &[ElementId],
        cstyle: &ContainerStyle,
        content: Rect,
        flex: &[f32],
        ctx: &mut LayoutCtx,
    ) {
        if cstyle.wrap {
            let (avail_main, avail_cross) = match cstyle.axis {
                Axis::Horizontal => (content.size.width, content.size.height),
                Axis::Vertical => (content.size.height, content.size.width),
            };
            if let Some((infos, _cut)) =
                self.flex_scratch(el, children, cstyle.axis, true, avail_main, avail_cross)
            {
                self.arrange_children_wrapped_infos(infos, cstyle, content, ctx);
            } else {
                let flow_idx: Vec<usize> = children
                    .iter()
                    .enumerate()
                    .filter(|(_, c)| !self.child_layout_style(**c).is_absolute())
                    .map(|(i, _)| i)
                    .collect();
                self.arrange_children_wrapped(children, &flow_idx, cstyle, content, flex, ctx);
            }
        } else {
            self.arrange_children_linear(el, children, cstyle, content, flex, ctx);
        }

        for &child in children {
            if self.child_layout_style(child).is_absolute() {
                self.arrange_absolute(child, content, ctx);
            }
        }
    }

    /// Warns when a fit-sized flex child holds fill content on the main axis
    /// but cannot grow itself, so that fill resolves against a collapsed box.
    ///
    /// Layout propagates `Fill` from a child to a fit-sized wrapper only when
    /// the wrapper has exactly one child (see `child_layout_style`). Overlaying
    /// another child on a `Stack` silently drops that propagation, so the stack
    /// stays at its intrinsic size; this catches that case in debug builds.
    #[cfg(debug_assertions)]
    fn warn_collapsed_fill_children(
        &self,
        infos: &[(ElementId, f32, f32, f32, f32, f32, f32, LayoutStyle)],
        cstyle: &ContainerStyle,
        avail_main: f32,
    ) {
        if !avail_main.is_finite() || avail_main <= 1.0 {
            return;
        }
        for (child, base, grow, _, _, _, _, cs) in infos {
            if *grow > 0.0 || *base + 1.0 >= avail_main {
                continue;
            }
            let main_len = match cstyle.axis {
                Axis::Horizontal => cs.width,
                Axis::Vertical => cs.height,
            };
            if !main_len.is_fit() || !self.subtree_fills_axis(*child, cstyle.axis) {
                continue;
            }
            let first = COLLAPSE_WARNED.with(|warned| warned.borrow_mut().insert(child.key()));
            if !first {
                continue;
            }
            log::warn!(
                "sequoia-view: {} child `{}` is fit-sized but contains fill/flex content on the \
                 main axis; it collapsed to {base:.0}px of {avail_main:.0}px. Give the child \
                 `.expand()`/`.fill_size()` or pass it through `child_flex(..)`; a wrapper with \
                 fill content must grow itself.",
                if cstyle.axis == Axis::Vertical {
                    "column"
                } else {
                    "row"
                },
                self.type_name_of(*child).unwrap_or_else(|| "?".into()),
            );
        }
    }

    /// Whether any element in the subtree asks for fill/flex growth on `axis`.
    #[cfg(debug_assertions)]
    fn subtree_fills_axis(&self, root: ElementId, axis: Axis) -> bool {
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            let cs = self.child_layout_style(id);
            let fills = match axis {
                Axis::Horizontal => cs.width.is_fill(),
                Axis::Vertical => cs.height.is_fill(),
            };
            if fills || cs.flex_weight() > 0.0 {
                return true;
            }
            let arena = self.inner.arena.borrow();
            if let Some(e) = arena.get(id) {
                stack.extend(e.children.iter().copied());
            }
        }
        false
    }

    fn arrange_children_linear(
        &self,
        el: ElementId,
        children: &[ElementId],
        cstyle: &ContainerStyle,
        content: Rect,
        flex: &[f32],
        ctx: &mut LayoutCtx,
    ) {
        let (avail_main, avail_cross) = match cstyle.axis {
            Axis::Horizontal => (content.size.width, content.size.height),
            Axis::Vertical => (content.size.height, content.size.width),
        };

        // Mirror `measure_children`: stop arranging once the main axis is
        // full. Absolute children are still arranged by `arrange_children`.
        let cull = Self::can_cull_main_axis(avail_main);
        let mut infos: Vec<(ElementId, f32, f32, f32, f32, f32, f32, LayoutStyle)> =
            Vec::with_capacity(children.len().min(256));
        let mut cut = None;
        if let Some((finfos, fcut)) =
            self.flex_scratch(el, children, cstyle.axis, false, avail_main, avail_cross)
        {
            infos = finfos
                .into_iter()
                .map(|i| {
                    (
                        i.child, i.base, i.grow, i.shrink, i.cross, i.min, i.max, i.cs,
                    )
                })
                .collect();
            cut = fcut;
        } else {
            let mut used_outer = 0.0_f32;
            let mut shrinkable = false;
            for (orig, &child) in children.iter().enumerate() {
                let extra = flex.get(orig).copied().unwrap_or(0.0);
                let cs = self.child_layout_style(child);
                if cs.is_absolute() {
                    continue;
                }
                let (base, grow, shrink, cross, mn, mx) = self.child_layout_info_full(
                    child,
                    &cs,
                    cstyle,
                    avail_main,
                    avail_cross,
                    extra,
                    ctx,
                );
                let fixed = Self::cullable_main(&cs, cstyle.axis, base, mn);
                shrinkable |= !fixed;
                if !infos.is_empty() {
                    used_outer += cstyle.gap;
                }
                used_outer += base;
                infos.push((child, base, grow, shrink, cross, mn, mx, cs));
                if cull && !shrinkable && used_outer > avail_main && fixed {
                    cut = Some(orig + 1);
                    break;
                }
            }
        }
        if let Some(cut) = cut {
            // Skipped rows keep no geometry this pass. Park their roots outside
            // every clip and mark them hidden so paint and hit testing do not
            // draw stale content at an old (or origin) rect.
            let parked = Rect::from_xywh(-1.0e6, -1.0e6, 0.0, 0.0);
            let mut arena = self.inner.arena.borrow_mut();
            for &child in &children[cut..] {
                if let Some(e) = arena.get_mut(child) {
                    e.rect.set(parked);
                    e.laid_out.set(false);
                }
            }
        }
        let child_styles: Vec<LayoutStyle> = infos.iter().map(|info| info.7).collect();
        let gaps = Self::main_gap_specs(&child_styles, cstyle.axis, cstyle.gap, avail_main);

        let resolved_gaps = {
            let items: Vec<FlexItem> = infos
                .iter()
                .map(|(_, b, g, s, _, mn, mx, _)| FlexItem::new(*b, *g, *s, *mn, *mx))
                .collect();
            let mut bases: Vec<f32> = infos.iter().map(|(_, b, ..)| *b).collect();
            let resolved = Self::distribute_main(&items, &mut bases, &gaps, avail_main);
            for (info, base) in infos.iter_mut().zip(bases) {
                info.1 = base;
            }
            resolved
        };

        #[cfg(debug_assertions)]
        self.warn_collapsed_fill_children(&infos, cstyle, avail_main);

        if avail_main.is_finite() {
            for info in infos.iter_mut() {
                if self.subtree_has_wrap_axis(info.0, cstyle.axis) {
                    let info_cs = info.7;
                    info.4 = self.constrained_cross(
                        info.0,
                        &info_cs,
                        cstyle.axis,
                        info.1,
                        avail_cross,
                        ctx,
                    );
                }
            }
        }

        let used_main: f32 =
            infos.iter().map(|(_, b, ..)| *b).sum::<f32>() + resolved_gaps.iter().sum::<f32>();
        let extra = Self::extra_main(avail_main, used_main);
        let (mut cursor, gap_step) = cstyle.justify.distribute(infos.len(), cstyle.gap, extra);

        let baseline_aligned: Vec<bool> = if cstyle.axis == Axis::Horizontal {
            infos
                .iter()
                .map(|(_, _, _, _, _, _, _, cs)| {
                    cs.effective_align(cstyle.align) == Align::Baseline
                })
                .collect()
        } else {
            vec![false; infos.len()]
        };
        let baselines: Vec<f32> = if baseline_aligned.iter().any(|&b| b) {
            infos
                .iter()
                .zip(&baseline_aligned)
                .map(|((child, base, _, _, cross, _, _, cs), &aligned)| {
                    if !aligned {
                        return 0.0;
                    }
                    let inner_h = (*cross - cs.margin.top - cs.margin.bottom).max(0.0);
                    let width = (*base - cs.margin_main(cstyle.axis)).max(0.0);
                    self.baseline_offset(*child, width, ctx).unwrap_or(inner_h)
                })
                .collect()
        } else {
            vec![0.0; infos.len()]
        };
        let max_baseline = baselines.iter().copied().fold(0.0_f32, f32::max);

        for (i, info) in infos.iter().enumerate() {
            let (child, base, _, _, cross, _, _, cs) = *info;
            if i > 0 {
                cursor += resolved_gaps.get(i - 1).copied().unwrap_or(0.0) + gap_step;
            }
            let (margin_main_start, margin_cross_start) = match cstyle.axis {
                Axis::Horizontal => (cs.margin.left, cs.margin.top),
                Axis::Vertical => (cs.margin.top, cs.margin.left),
            };
            let (cross_off, cross_size) = self.place_cross(child, &cs, cstyle, cross, avail_cross);
            let shift = Self::indent_cross_shift(&cs, cstyle.axis, avail_cross);
            let baseline_shift = if baseline_aligned[i] {
                (max_baseline - baselines[i]).max(0.0)
            } else {
                0.0
            };
            let base_inner = (base - cs.margin_main(cstyle.axis)).max(0.0);
            let (rx, ry, rw, rh) = match cstyle.axis {
                Axis::Horizontal => (
                    content.left() + cursor + margin_main_start,
                    content.top() + cross_off + shift + baseline_shift,
                    base_inner,
                    cross_size,
                ),
                Axis::Vertical => (
                    content.left() + cross_off + shift,
                    content.top() + cursor + margin_main_start,
                    cross_size,
                    base_inner,
                ),
            };
            let _ = margin_cross_start;
            cursor += base;
            if i + 1 == infos.len() {
                cursor += resolved_gaps.last().copied().unwrap_or(0.0);
            }
            self.arrange(
                child,
                Rect::from_xywh(rx, ry, rw.max(0.0), rh.max(0.0)),
                ctx,
            );
        }
    }

    fn arrange_children_wrapped(
        &self,
        children: &[ElementId],
        flow_idx: &[usize],
        cstyle: &ContainerStyle,
        content: Rect,
        flex: &[f32],
        ctx: &mut LayoutCtx,
    ) {
        let (avail_main, avail_cross) = match cstyle.axis {
            Axis::Horizontal => (content.size.width, content.size.height),
            Axis::Vertical => (content.size.height, content.size.width),
        };
        let n = flow_idx.len();
        if n == 0 {
            return;
        }
        let mut bases = Vec::with_capacity(n);
        let mut crosses = Vec::with_capacity(n);
        let mut items = Vec::with_capacity(n);
        let mut ids = Vec::with_capacity(n);
        let mut styles = Vec::with_capacity(n);
        for &orig in flow_idx {
            let child = children[orig];
            let extra = flex.get(orig).copied().unwrap_or(0.0);
            let cs = self.child_layout_style(child);
            let (base, grow, shrink, cross, mn, mx) = self.child_layout_info_full(
                child,
                &cs,
                cstyle,
                avail_main,
                avail_cross,
                extra,
                ctx,
            );
            ids.push(child);
            styles.push(cs);
            bases.push(base);
            crosses.push(cross);
            items.push(FlexItem::new(base, grow, shrink, mn, mx));
        }
        self.arrange_wrapped_lines(cstyle, content, ctx, ids, styles, bases, crosses, items);
    }

    /// Wrapped placement from flex infos captured during measure (see
    /// [`FlexScratch`]); skips the per-child measure/style gather.
    fn arrange_children_wrapped_infos(
        &self,
        infos: Vec<FlexInfo>,
        cstyle: &ContainerStyle,
        content: Rect,
        ctx: &mut LayoutCtx,
    ) {
        let mut ids = Vec::with_capacity(infos.len());
        let mut styles = Vec::with_capacity(infos.len());
        let mut bases = Vec::with_capacity(infos.len());
        let mut crosses = Vec::with_capacity(infos.len());
        let mut items = Vec::with_capacity(infos.len());
        for info in infos {
            ids.push(info.child);
            styles.push(info.cs);
            bases.push(info.base);
            crosses.push(info.cross);
            items.push(FlexItem::new(
                info.base,
                info.grow,
                info.shrink,
                info.min,
                info.max,
            ));
        }
        self.arrange_wrapped_lines(cstyle, content, ctx, ids, styles, bases, crosses, items);
    }

    fn arrange_wrapped_lines(
        &self,
        cstyle: &ContainerStyle,
        content: Rect,
        ctx: &mut LayoutCtx,
        ids: Vec<ElementId>,
        styles: Vec<LayoutStyle>,
        mut bases: Vec<f32>,
        mut crosses: Vec<f32>,
        items: Vec<FlexItem>,
    ) {
        let (avail_main, avail_cross) = match cstyle.axis {
            Axis::Horizontal => (content.size.width, content.size.height),
            Axis::Vertical => (content.size.height, content.size.width),
        };
        let lines = wrap_lines(&bases, avail_main, cstyle.gap);

        let mut line_crosses: Vec<f32> = Vec::with_capacity(lines.len());
        for &(s, e) in &lines {
            let mut line_sizes = bases[s..e].to_vec();
            distribute_flex(
                &items[s..e],
                &mut line_sizes,
                cstyle.main_gaps_total(e - s),
                avail_main,
            );
            for (k, v) in (s..e).zip(line_sizes) {
                bases[k] = v;
            }

            if avail_main.is_finite() {
                for k in s..e {
                    if self.subtree_has_wrap_axis(ids[k], cstyle.axis) {
                        crosses[k] = self.constrained_cross(
                            ids[k],
                            &styles[k],
                            cstyle.axis,
                            bases[k],
                            avail_cross,
                            ctx,
                        );
                    }
                }
            }
            line_crosses.push(crosses[s..e].iter().cloned().fold(0.0f32, f32::max));
        }
        let total_cross: f32 = line_crosses.iter().sum::<f32>()
            + cstyle.cross_gap * lines.len().saturating_sub(1) as f32;
        let cross_extra = if avail_cross.is_finite() {
            (avail_cross - total_cross).max(0.0)
        } else {
            0.0
        };
        let (mut cross_cursor, cross_step) = match cstyle.align_content {
            Align::Start | Align::Baseline => (0.0, 0.0),
            Align::Center => (cross_extra * 0.5, 0.0),
            Align::End => (cross_extra, 0.0),
            Align::Stretch if line_crosses.len() > 1 => {
                (0.0, cross_extra / (line_crosses.len() - 1) as f32)
            }
            Align::Stretch => (0.0, 0.0),
        };

        for (li, &(s, e)) in lines.iter().enumerate() {
            let line_cross = line_crosses[li];
            if li > 0 {
                cross_cursor += cstyle.cross_gap + cross_step;
            }
            let used: f32 = bases[s..e].iter().sum::<f32>() + cstyle.main_gaps_total(e - s);
            let line_extra = if avail_main.is_finite() {
                (avail_main - used).max(0.0)
            } else {
                0.0
            };
            let (mut cursor, gap_step) = cstyle.justify.distribute(e - s, cstyle.gap, line_extra);
            for k in s..e {
                if k > s {
                    cursor += cstyle.gap + gap_step;
                }
                let child = ids[k];
                let cs = styles[k];
                let margin_main_start = match cstyle.axis {
                    Axis::Horizontal => cs.margin.left,
                    Axis::Vertical => cs.margin.top,
                };
                let (cross_off, cross_size) =
                    self.place_cross(child, &cs, cstyle, crosses[k], line_cross);
                let base_inner = (bases[k] - cs.margin_main(cstyle.axis)).max(0.0);
                let (rx, ry, rw, rh) = match cstyle.axis {
                    Axis::Horizontal => (
                        content.left() + cursor + margin_main_start,
                        content.top() + cross_cursor + cross_off,
                        base_inner,
                        cross_size,
                    ),
                    Axis::Vertical => (
                        content.left() + cross_cursor + cross_off,
                        content.top() + cursor + margin_main_start,
                        cross_size,
                        base_inner,
                    ),
                };
                cursor += bases[k];
                self.arrange(
                    child,
                    Rect::from_xywh(rx, ry, rw.max(0.0), rh.max(0.0)),
                    ctx,
                );
            }
            cross_cursor += line_cross;
        }
    }

    fn arrange_grid(
        &self,
        el: ElementId,
        children: &[ElementId],
        grid: &GridStyle,
        placements: &[GridPlacement],
        content: Rect,
        ctx: &mut LayoutCtx,
    ) {
        let mut stored_styles: Option<Vec<LayoutStyle>> = None;
        let (cells, widths, heights, xs, ys, child_sizes) = if let Some(g) =
            self.grid_scratch(el, children, content.size)
        {
            stored_styles = Some(g.styles.clone());
            (g.cells, g.widths, g.heights, g.xs, g.ys, g.child_sizes)
        } else {
            let (content_col, content_row, cells, nrows_needed, child_sizes, _styles) =
                self.grid_content_sizes(children, grid, placements, content.size, ctx);
            let widths = resolve_tracks(
                &grid.columns,
                &content_col,
                content.size.width,
                grid.column_gap,
            );
            let rows = Self::grid_rows(grid, nrows_needed);
            let heights = resolve_tracks(&rows, &content_row, content.size.height, grid.row_gap);
            let xs = track_offsets(&widths, grid.column_gap);
            let ys = track_offsets(&heights, grid.row_gap);
            (cells, widths, heights, xs, ys, child_sizes)
        };

        for (i, &child) in children.iter().enumerate() {
            // On a scratch hit the styles were just validated against the
            // live ones; reuse them instead of fetching again.
            let cs = stored_styles
                .as_ref()
                .and_then(|styles| styles.get(i).copied())
                .unwrap_or_else(|| self.child_layout_style(child));
            if cs.is_absolute() {
                self.arrange_absolute(child, content, ctx);
                continue;
            }
            let (col, row, col_span, row_span) = cells.get(i).copied().unwrap_or((0, 0, 1, 1));
            if col_span == 0 {
                continue;
            }

            let cw = (col..(col + col_span).min(widths.len()))
                .map(|c| widths[c])
                .sum::<f32>()
                + grid.column_gap * col_span.saturating_sub(1) as f32;
            let ch = (row..(row + row_span).min(heights.len()))
                .map(|r| heights[r])
                .sum::<f32>()
                + grid.row_gap * row_span.saturating_sub(1) as f32;
            let m = match child_sizes.get(i).copied().flatten() {
                Some(s) => s,
                None => {
                    let col_max = self.track_cap(grid.columns.get(col), content.size.width);
                    self.measure(
                        child,
                        Constraints {
                            min: Size::ZERO,
                            max: Size::new(col_max, f32::INFINITY),
                        },
                        ctx,
                    )
                }
            };
            let eff_h = cs.effective_align(grid.align_items);
            let eff_w = cs.effective_align(grid.justify_items);

            let mut w = cs
                .clamp_width(resolve_cross(cs.width, m.width, cw))
                .max(0.0);
            let mut h = cs
                .clamp_height(resolve_cross(cs.height, m.height, ch))
                .max(0.0);
            if eff_w == Align::Stretch && matches!(cs.width, Length::Fit) && cw.is_finite() {
                w = (cw - cs.margin.horizontal_sum())
                    .max(0.0)
                    .min(cs.max_width)
                    .max(cs.min_width);
            }
            if eff_h == Align::Stretch && matches!(cs.height, Length::Fit) && ch.is_finite() {
                h = (ch - cs.margin.vertical_sum())
                    .max(0.0)
                    .min(cs.max_height)
                    .max(cs.min_height);
            }
            let cell_x = content.left() + xs.get(col).copied().unwrap_or(0.0);
            let cell_y = content.top() + ys.get(row).copied().unwrap_or(0.0);
            let avail_w = (cw - cs.margin.horizontal_sum()).max(0.0);
            let avail_h = (ch - cs.margin.vertical_sum()).max(0.0);
            let ox = match eff_w {
                Align::Start | Align::Stretch | Align::Baseline => 0.0,
                Align::Center => ((avail_w - w).max(0.0)) * 0.5,
                Align::End => (avail_w - w).max(0.0),
            };
            let oy = match eff_h {
                Align::Start | Align::Stretch | Align::Baseline => 0.0,
                Align::Center => ((avail_h - h).max(0.0)) * 0.5,
                Align::End => (avail_h - h).max(0.0),
            };
            self.arrange(
                child,
                Rect::from_xywh(
                    cell_x + cs.margin.left + ox,
                    cell_y + cs.margin.top + oy,
                    w,
                    h,
                ),
                ctx,
            );
        }
    }

    fn measure_dock(
        &self,
        children: &[ElementId],
        dstyle: &DockStyle,
        inner_avail: Size,
        ctx: &mut LayoutCtx,
    ) -> (f32, f32) {
        let flow: Vec<ElementId> = children
            .iter()
            .copied()
            .filter(|c| !self.child_layout_style(*c).is_absolute())
            .collect();
        let n = flow.len();
        if n == 0 {
            return (0.0, 0.0);
        }
        let gap = sanitize_gap(dstyle.gap);

        let order = dock_layout_order(&dstyle.docks, dstyle.last_child_fill, dstyle.ordered, n);
        let mut remaining = Size::new(inner_avail.width.max(0.0), inner_avail.height.max(0.0));
        let mut measured = vec![Size::ZERO; n];
        let mut thick = vec![0.0_f32; n];

        for (pos, &i) in order.iter().enumerate() {
            let child = flow[i];
            let d = resolve_dock(&dstyle.docks, dstyle.last_child_fill, dstyle.ordered, i, n);
            let max = match d {
                Dock::Left | Dock::Right => Size::new(f32::INFINITY, remaining.height),
                Dock::Top | Dock::Bottom => Size::new(remaining.width, f32::INFINITY),
                Dock::Fill => remaining,
            };
            let m = self.measure(child, Constraints::loose(max), ctx);
            let cs = self.child_layout_style(child);
            let t = match d {
                Dock::Left | Dock::Right => Self::clamp_dock_thickness(
                    cs.clamp_width(dock_thickness(cs.width, m.width, remaining.width)),
                    remaining.width,
                ),
                Dock::Top | Dock::Bottom => Self::clamp_dock_thickness(
                    cs.clamp_height(dock_thickness(cs.height, m.height, remaining.height)),
                    remaining.height,
                ),
                Dock::Fill => 0.0,
            };
            measured[i] = m;
            thick[i] = t;
            remaining = Self::shrink_dock_remaining(remaining, d, t, gap, pos, n);
        }

        let mut cw = 0.0_f32;
        let mut ch = 0.0_f32;
        // In forward order the gap test is `pos + 1 < n`; in this reversed
        // enumeration the forward-last item comes first, so the test is
        // simply `rev_pos > 0` — no `position()` scan per child.
        for (rev_pos, &i) in order.iter().rev().enumerate() {
            let m = measured[i];
            let has_next = rev_pos > 0;
            match resolve_dock(&dstyle.docks, dstyle.last_child_fill, dstyle.ordered, i, n) {
                Dock::Fill => {
                    cw = cw.max(m.width);
                    ch = ch.max(m.height);
                }
                Dock::Left | Dock::Right => {
                    cw += thick[i];
                    if has_next {
                        cw += gap;
                    }
                    ch = ch.max(m.height);
                }
                Dock::Top | Dock::Bottom => {
                    cw = cw.max(m.width);
                    ch += thick[i];
                    if has_next {
                        ch += gap;
                    }
                }
            }
        }
        (cw.max(0.0), ch.max(0.0))
    }

    fn arrange_dock(
        &self,
        children: &[ElementId],
        dstyle: &DockStyle,
        content: Rect,
        ctx: &mut LayoutCtx,
    ) {
        let flow: Vec<ElementId> = children
            .iter()
            .copied()
            .filter(|c| !self.child_layout_style(*c).is_absolute())
            .collect();
        let n = flow.len();
        let gap = sanitize_gap(dstyle.gap);
        let order = dock_layout_order(&dstyle.docks, dstyle.last_child_fill, dstyle.ordered, n);
        let mut remaining = content;
        for (pos, &i) in order.iter().enumerate() {
            let child = flow[i];
            let d = resolve_dock(&dstyle.docks, dstyle.last_child_fill, dstyle.ordered, i, n);
            let max = match d {
                Dock::Left | Dock::Right => {
                    Size::new(f32::INFINITY, remaining.size.height.max(0.0))
                }
                Dock::Top | Dock::Bottom => Size::new(remaining.size.width.max(0.0), f32::INFINITY),
                Dock::Fill => Size::new(
                    remaining.size.width.max(0.0),
                    remaining.size.height.max(0.0),
                ),
            };
            let m = self.measure(child, Constraints::loose(max), ctx);
            let cs = self.child_layout_style(child);
            let rect = match d {
                Dock::Left => {
                    let t = Self::clamp_dock_thickness(
                        cs.clamp_width(dock_thickness(cs.width, m.width, remaining.size.width)),
                        remaining.size.width,
                    );
                    let h = cs.clamp_height(remaining.size.height.max(0.0)).max(0.0);
                    Rect::from_xywh(remaining.left(), remaining.top(), t, h)
                }
                Dock::Right => {
                    let t = Self::clamp_dock_thickness(
                        cs.clamp_width(dock_thickness(cs.width, m.width, remaining.size.width)),
                        remaining.size.width,
                    );
                    let h = cs.clamp_height(remaining.size.height.max(0.0)).max(0.0);
                    Rect::from_xywh(remaining.right() - t, remaining.top(), t, h)
                }
                Dock::Top => {
                    let t = Self::clamp_dock_thickness(
                        cs.clamp_height(dock_thickness(cs.height, m.height, remaining.size.height)),
                        remaining.size.height,
                    );
                    let w = cs.clamp_width(remaining.size.width.max(0.0)).max(0.0);
                    Rect::from_xywh(remaining.left(), remaining.top(), w, t)
                }
                Dock::Bottom => {
                    let t = Self::clamp_dock_thickness(
                        cs.clamp_height(dock_thickness(cs.height, m.height, remaining.size.height)),
                        remaining.size.height,
                    );
                    let w = cs.clamp_width(remaining.size.width.max(0.0)).max(0.0);
                    Rect::from_xywh(remaining.left(), remaining.bottom() - t, w, t)
                }
                Dock::Fill => {
                    let w = cs.clamp_width(remaining.size.width.max(0.0)).max(0.0);
                    let h = cs.clamp_height(remaining.size.height.max(0.0)).max(0.0);
                    Rect::from_xywh(remaining.left(), remaining.top(), w, h)
                }
            };
            self.arrange(
                child,
                Rect::from_xywh(
                    rect.left(),
                    rect.top(),
                    rect.size.width.max(0.0),
                    rect.size.height.max(0.0),
                ),
                ctx,
            );
            remaining = Self::shrink_dock_rect(
                remaining,
                d,
                Self::dock_rect_thickness(rect, d),
                gap,
                pos,
                n,
            );
        }
        for &child in children {
            if self.child_layout_style(child).is_absolute() {
                self.arrange_absolute(child, content, ctx);
            }
        }
    }

    fn dock_rect_thickness(rect: Rect, d: Dock) -> f32 {
        match d {
            Dock::Left | Dock::Right => rect.size.width.max(0.0),
            Dock::Top | Dock::Bottom => rect.size.height.max(0.0),
            Dock::Fill => 0.0,
        }
    }

    fn clamp_dock_thickness(thickness: f32, remaining: f32) -> f32 {
        let t = if thickness.is_finite() {
            thickness.max(0.0)
        } else {
            0.0
        };
        if remaining.is_finite() {
            t.min(remaining.max(0.0))
        } else {
            t
        }
    }

    fn shrink_dock_remaining(
        remaining: Size,
        d: Dock,
        thickness: f32,
        gap: f32,
        index: usize,
        count: usize,
    ) -> Size {
        let extra = if d.is_side() && index + 1 < count {
            gap
        } else {
            0.0
        };
        let sub = thickness + extra;
        match d {
            Dock::Left | Dock::Right => {
                Size::new(shrink_dock_axis(remaining.width, sub), remaining.height)
            }
            Dock::Top | Dock::Bottom => {
                Size::new(remaining.width, shrink_dock_axis(remaining.height, sub))
            }
            Dock::Fill => Size::ZERO,
        }
    }

    fn shrink_dock_rect(
        remaining: Rect,
        d: Dock,
        thickness: f32,
        gap: f32,
        index: usize,
        count: usize,
    ) -> Rect {
        let extra = if d.is_side() && index + 1 < count {
            gap
        } else {
            0.0
        };
        let sub = thickness + extra;
        match d {
            Dock::Left => Rect::from_xywh(
                remaining.left() + sub,
                remaining.top(),
                shrink_dock_axis(remaining.size.width, sub),
                remaining.size.height.max(0.0),
            ),
            Dock::Right => Rect::from_xywh(
                remaining.left(),
                remaining.top(),
                shrink_dock_axis(remaining.size.width, sub),
                remaining.size.height.max(0.0),
            ),
            Dock::Top => Rect::from_xywh(
                remaining.left(),
                remaining.top() + sub,
                remaining.size.width.max(0.0),
                shrink_dock_axis(remaining.size.height, sub),
            ),
            Dock::Bottom => Rect::from_xywh(
                remaining.left(),
                remaining.top(),
                remaining.size.width.max(0.0),
                shrink_dock_axis(remaining.size.height, sub),
            ),
            Dock::Fill => Rect::from_xywh(remaining.left(), remaining.top(), 0.0, 0.0),
        }
    }

    /// A linear container can stop at the visible main-axis extent only when
    /// that extent is bounded. An unbounded axis (a scroll view measuring its
    /// content) must see every child so the scroll range stays correct.
    fn can_cull_main_axis(avail_main: f32) -> bool {
        avail_main.is_finite() && avail_main >= 0.0
    }

    /// Whether a child may be the last laid-out item before the cut: it must
    /// not claim flexible space, must not shrink into view below its base, and
    /// must not pull later siblings back with a negative margin.
    fn cullable_main(cs: &LayoutStyle, axis: Axis, base: f32, min: f32) -> bool {
        let (start, end) = match axis {
            Axis::Horizontal => (cs.margin.left, cs.margin.right),
            Axis::Vertical => (cs.margin.top, cs.margin.bottom),
        };
        let auto_main = match axis {
            Axis::Horizontal => cs.width,
            Axis::Vertical => cs.height,
        };
        start >= 0.0
            && end >= 0.0
            && cs.flex_weight() <= 0.0
            && !auto_main.is_fill()
            && min + 0.01 >= base
    }

    fn extra_main(avail_main: f32, used_main: f32) -> f32 {
        if avail_main.is_finite() {
            (avail_main - used_main).max(0.0)
        } else {
            0.0
        }
    }

    fn sanitize_gap_value(v: f32) -> f32 {
        if v.is_finite() { v.max(0.0) } else { 0.0 }
    }

    fn main_gap_spec(
        trailing: Option<Length>,
        leading: Option<Length>,
        default_gap: f32,
        avail_main: f32,
    ) -> (f32, f32) {
        let mut fixed = 0.0;
        let mut fill = 0.0;
        let mut any = false;
        for indent in [trailing, leading].into_iter().flatten() {
            any = true;
            match indent {
                Length::Px(v) => fixed += Self::sanitize_gap_value(v),
                Length::Percent(p) => {
                    if avail_main.is_finite() {
                        let p = Self::sanitize_gap_value(p);
                        fixed += (avail_main * p / 100.0).max(0.0);
                    }
                }
                Length::Fill(w) => fill += Self::sanitize_gap_value(w),
                Length::Fit => {}
            }
        }
        if !any {
            fixed = Self::sanitize_gap_value(default_gap);
        }
        (fixed, fill)
    }

    fn main_gap_specs(
        styles: &[LayoutStyle],
        axis: Axis,
        default_gap: f32,
        avail_main: f32,
    ) -> Vec<(f32, f32)> {
        let mut gaps = Vec::with_capacity(styles.len());
        for pair in styles.windows(2) {
            gaps.push(Self::main_gap_spec(
                pair[0].indent_main_end(axis),
                pair[1].indent_main_start(axis),
                default_gap,
                avail_main,
            ));
        }
        if let Some(last) = styles.last() {
            gaps.push(Self::main_gap_spec(
                None,
                last.indent_main_end(axis),
                0.0,
                avail_main,
            ));
        }
        gaps
    }

    fn distribute_main(
        items: &[FlexItem],
        sizes: &mut [f32],
        gaps: &[(f32, f32)],
        avail_main: f32,
    ) -> Vec<f32> {
        let fixed_total: f32 = gaps.iter().map(|gap| gap.0).sum();
        let fill_count = gaps.iter().filter(|gap| gap.1 > 0.0).count();
        if fill_count == 0 {
            distribute_flex(items, sizes, fixed_total, avail_main);
            return gaps.iter().map(|gap| gap.0).collect();
        }

        let mut combined = Vec::with_capacity(items.len() + fill_count);
        let mut combined_sizes = Vec::with_capacity(items.len() + fill_count);
        combined.extend_from_slice(items);
        combined_sizes.extend_from_slice(sizes);

        let mut slots = Vec::with_capacity(fill_count);
        for (gap_index, gap) in gaps.iter().enumerate() {
            if gap.1 > 0.0 {
                slots.push((gap_index, combined.len()));
                combined.push(FlexItem::new(0.0, gap.1, 0.0, 0.0, f32::INFINITY));
                combined_sizes.push(0.0);
            }
        }

        distribute_flex(&combined, &mut combined_sizes, fixed_total, avail_main);
        sizes.copy_from_slice(&combined_sizes[..items.len()]);

        let mut resolved: Vec<f32> = gaps.iter().map(|gap| gap.0).collect();
        for (gap_index, slot) in slots {
            resolved[gap_index] += combined_sizes[slot];
        }
        resolved
    }

    fn resolve_cross_indent(indent: Length, avail_cross: f32) -> f32 {
        match indent {
            Length::Px(v) => Self::sanitize_gap_value(v),
            Length::Percent(p) => {
                if avail_cross.is_finite() {
                    let p = Self::sanitize_gap_value(p);
                    (avail_cross * p / 100.0).max(0.0)
                } else {
                    0.0
                }
            }
            Length::Fill(_) | Length::Fit => 0.0,
        }
    }

    fn indent_cross_shift(cs: &LayoutStyle, axis: Axis, avail_cross: f32) -> f32 {
        let start = cs
            .indent_cross_start(axis)
            .map(|v| Self::resolve_cross_indent(v, avail_cross))
            .unwrap_or(0.0);
        let end = cs
            .indent_cross_end(axis)
            .map(|v| Self::resolve_cross_indent(v, avail_cross))
            .unwrap_or(0.0);
        start - end
    }

    fn place_cross(
        &self,
        child: ElementId,
        cs: &LayoutStyle,
        cstyle: &ContainerStyle,
        cross: f32,
        avail_cross: f32,
    ) -> (f32, f32) {
        if !self.has_view(child) {
            return (0.0, 0.0);
        }
        let cs = *cs;
        let eff = cs.effective_align(cstyle.align);
        let (m_start, m_end) = match cstyle.axis {
            Axis::Horizontal => (cs.margin.top, cs.margin.bottom),
            Axis::Vertical => (cs.margin.left, cs.margin.right),
        };
        let m_total = m_start + m_end;
        let cross_inner = (cross - m_total).max(0.0);

        let floor = {
            let (cross_len, explicit_min, explicit_max) = match cstyle.axis {
                Axis::Horizontal => (cs.height, cs.min_height, cs.max_height),
                Axis::Vertical => (cs.width, cs.min_width, cs.max_width),
            };
            let px = match cross_len {
                Length::Px(v) if v.is_finite() => v.max(0.0),
                _ => 0.0,
            };
            let explicit_min = if explicit_min.is_finite() {
                explicit_min.max(0.0)
            } else {
                0.0
            };
            let mx = if explicit_max.is_nan() || explicit_max == f32::INFINITY {
                f32::INFINITY
            } else {
                explicit_max.max(0.0)
            };

            let content_floor = match cross_len {
                Length::Fit => cross_inner,
                _ => 0.0,
            };
            px.max(explicit_min).max(content_floor).min(mx)
        };

        let avail_inner = if avail_cross.is_finite() {
            (avail_cross - m_total).max(0.0)
        } else {
            f32::INFINITY
        };
        let placed_inner = cross_inner.min(avail_inner).max(floor);
        let slack = if avail_inner.is_finite() {
            (avail_inner - placed_inner).max(0.0)
        } else {
            0.0
        };
        match eff {
            Align::Start | Align::Baseline => (m_start, placed_inner),
            Align::Center => (m_start + slack * 0.5, placed_inner),
            Align::End => (m_start + slack, placed_inner),
            Align::Stretch => {
                let (auto_cross, max_cross) = match cstyle.axis {
                    Axis::Horizontal => (matches!(cs.height, Length::Fit), cs.max_height),
                    Axis::Vertical => (matches!(cs.width, Length::Fit), cs.max_width),
                };

                if auto_cross && avail_inner.is_finite() {
                    let stretched = avail_inner.min(max_cross).max(floor).max(0.0);
                    (m_start, stretched)
                } else {
                    (m_start, placed_inner)
                }
            }
        }
    }

    pub(crate) fn arrange_absolute(&self, child: ElementId, content: Rect, ctx: &mut LayoutCtx) {
        let cs = self.child_layout_style(child);
        let Some(inset) = cs.absolute_inset_of() else {
            let m = self.measure(child, Constraints::loose(content.size), ctx);
            let w = cs
                .clamp_width(resolve_cross(cs.width, m.width, content.size.width))
                .max(0.0);
            let h = cs
                .clamp_height(resolve_cross(cs.height, m.height, content.size.height))
                .max(0.0);
            self.arrange(
                child,
                Rect::from_xywh(
                    content.left() + cs.margin.left,
                    content.top() + cs.margin.top,
                    w,
                    h,
                ),
                ctx,
            );
            return;
        };
        let ml = cs.margin.left;
        let mt = cs.margin.top;
        let mr = cs.margin.right;
        let mb = cs.margin.bottom;
        let avail_w = (content.size.width - ml - mr).max(0.0);
        let avail_h = (content.size.height - mt - mb).max(0.0);
        let m = self.measure(child, Constraints::loose(Size::new(avail_w, avail_h)), ctx);

        let mut w = resolve_cross(cs.width, m.width, avail_w);
        let mut h = resolve_cross(cs.height, m.height, avail_h);
        if let (Some(l), Some(r)) = (inset.left, inset.right)
            && (matches!(cs.width, Length::Fit) || matches!(cs.width, Length::Fill(_)))
        {
            w = (content.size.width - l.max(0.0) - r.max(0.0) - ml - mr).max(0.0);
        }
        if let (Some(t), Some(b)) = (inset.top, inset.bottom)
            && (matches!(cs.height, Length::Fit) || matches!(cs.height, Length::Fill(_)))
        {
            h = (content.size.height - t.max(0.0) - b.max(0.0) - mt - mb).max(0.0);
        }
        w = cs.clamp_width(w).max(0.0);
        h = cs.clamp_height(h).max(0.0);
        let x = match (inset.left, inset.right) {
            (Some(l), _) => content.left() + l + ml,
            (None, Some(r)) => content.right() - r - mr - w,
            (None, None) => content.left() + ml,
        };
        let y = match (inset.top, inset.bottom) {
            (Some(t), _) => content.top() + t + mt,
            (None, Some(b)) => content.bottom() - b - mb - h,
            (None, None) => content.top() + mt,
        };
        self.arrange(child, Rect::from_xywh(x, y, w, h), ctx);
    }

    fn paint_rec(
        &self,
        id: ElementId,
        parent_offset: Vec2,
        parent_scale: f32,
        parent_transform: Transform,
        list: &mut RenderList,
        text: &mut TextSystem,
        cull: CullCtx,
        pass: PaintPass<'_>,
        level: usize,
    ) {
        let depth = list.clip_depth();
        let opacity_depth = list.opacity_depth();
        let transform_depth = list.transform_depth();
        match std::panic::catch_unwind(AssertUnwindSafe(|| {
            self.paint_rec_inner(
                id,
                parent_offset,
                parent_scale,
                parent_transform,
                &mut *list,
                &mut *text,
                cull,
                pass,
                level,
            )
        })) {
            Ok(()) => {}
            Err(_) => {
                list.truncate_clips(depth);
                list.truncate_opacity(opacity_depth);
                list.truncate_transforms(transform_depth);
                let type_name = self.type_name_of(id).unwrap_or_else(|| "?".into());
                self.record_error(id, type_name, "paint panicked".to_string());
            }
        }
    }

    fn paint_rec_inner(
        &self,
        id: ElementId,
        parent_offset: Vec2,
        parent_scale: f32,
        parent_transform: Transform,
        list: &mut RenderList,
        text: &mut TextSystem,
        cull: CullCtx,
        pass: PaintPass<'_>,
        level: usize,
    ) {
        if level > MAX_TREE_WALK_DEPTH {
            log::warn!(
                "sequoia-view: paint recursion deeper than {MAX_TREE_WALK_DEPTH} levels — \
                 skipping subtree"
            );
            return;
        }
        let Some(v) = self.view_rc(id) else { return };
        let (base_rect, laid_out) = {
            let arena = self.inner.arena.borrow();
            match arena.get(id) {
                Some(e) => (e.rect.get(), e.laid_out.get()),
                None => return,
            }
        };
        if !laid_out {
            // Layout culled this subtree past the visible main-axis extent.
            // Its descendants may still hold old rects, so stop at the root.
            return;
        }

        let own = v.paint_offset_ctx_erased(self, id);
        let acc = Vec2::new(parent_offset.x + own.x, parent_offset.y + own.y);
        let rect = if acc.x == 0.0 && acc.y == 0.0 {
            base_rect
        } else {
            base_rect.translate(acc)
        };

        let scale = {
            let own = v.paint_scale_ctx_erased(self, id);
            let own = if own.is_finite() && own > 0.0 {
                own
            } else {
                1.0
            };
            (parent_scale * own).max(0.0)
        };
        let rect = if (scale - 1.0).abs() > f32::EPSILON {
            let cx = rect.origin.x + rect.size.width * 0.5;
            let cy = rect.origin.y + rect.size.height * 0.5;
            let w = (rect.size.width * scale).max(0.0);
            let h = (rect.size.height * scale).max(0.0);
            Rect::from_xywh(cx - w * 0.5, cy - h * 0.5, w, h)
        } else {
            rect
        };

        let own_rotation = {
            let d = v.paint_rotation_ctx_erased(self, id);
            if d.is_finite() { d } else { 0.0 }
        };
        let own_transform = if own_rotation.abs() > 0.001 {
            Transform::rotate_around_degrees(own_rotation, rect.center())
        } else {
            Transform::IDENTITY
        };
        let total_transform = parent_transform.then(own_transform);
        let pushes_transform = !own_transform.is_identity();
        if pushes_transform {
            list.push_transform(own_transform);
        }

        let paint_bounds = total_transform.apply_rect_aabb(rect);

        let opacity = v
            .paint_opacity_ctx_erased(self, id)
            .map(|o| {
                if o.is_finite() {
                    o.clamp(0.0, 1.0)
                } else {
                    1.0
                }
            })
            .unwrap_or(1.0);
        let pushes_opacity = opacity < 1.0 - f32::EPSILON;
        if pushes_opacity {
            list.push_opacity(opacity);
        }

        let clip = list.active_clip();
        let clip_self = v.clip_self_erased();
        if cull.fully_clipped(paint_bounds, clip, clip_self) {
            // The pixels are invisible, but `paint_self` also carries the
            // per-frame work (`Presence` finishing an exit, `Portal` syncing
            // its overlay). Skipping it froze that state while off screen.
            self.paint_self_culled(id, rect, list, text, pass);
            if pushes_opacity {
                list.pop_opacity();
            }
            if pushes_transform {
                list.pop_transform();
            }
            return;
        }
        if !cull.intersects(paint_bounds, clip) {
            self.paint_self_culled(id, rect, list, text, pass);
            self.paint_children(
                id,
                acc,
                scale,
                total_transform,
                list,
                text,
                cull,
                pass,
                level + 1,
            );
            if pushes_opacity {
                list.pop_opacity();
            }
            if pushes_transform {
                list.pop_transform();
            }
            return;
        }

        let should_clip =
            clip_self || v.layout_style_ctx_erased(self, id).overflow == Overflow::Hidden;
        if should_clip {
            let clip_rect = if pushes_transform { paint_bounds } else { rect };
            let r = v.clip_radius_erased();
            if r > 0.0 {
                list.push_rounded_clip(clip_rect, r);
            } else {
                list.push_clip(clip_rect);
            }
        }

        let surface_target = v.surface_target_erased();
        let foreground_filter = v.foreground_filter_erased().filter(|f| !f.is_empty());
        let cacheable =
            v.cache_layer_erased() && surface_target.is_none() && foreground_filter.is_none();

        let cache = if cacheable {
            let revision = self
                .inner
                .arena
                .borrow()
                .get(id)
                .map(|e| e.revision)
                .unwrap_or(0);
            let key = LayerKey {
                element_id: id.key(),
                revision,
            };
            let interact = self.inner.interact.get();
            let stamp = LayerStamp {
                rect,
                scale,
                transform: total_transform,
                clip: list.active_clip(),
                rounded_clip: list.active_rounded_clip(),
                opacity: list.active_opacity(),
                text_atlas: text.atlas().id(),
                text_epoch: text.atlas().epoch(),
                window: self.inner.window.get(),
                hovered: self.interaction_target_within(id, interact.hovered),
                pressed: self.interaction_target_within(id, interact.pressed),
                focused: self.interaction_target_within(id, interact.focus),
                captured: self.interaction_target_within(id, interact.captured),
                cull,
            };
            if let Some(hit) = self.inner.layers.borrow().get_stamped(key, &stamp) {
                pass.session.borrow_mut().layer_hits += 1;
                list.append(&hit);
                if should_clip {
                    list.pop_clip();
                }
                if pushes_opacity {
                    list.pop_opacity();
                }
                if pushes_transform {
                    list.pop_transform();
                }
                return;
            }
            pass.session.borrow_mut().layer_misses += 1;
            self.inner.layers.borrow_mut().invalidate_element(id.key());
            let surfaces = self.inner.surfaces.borrow().len();
            Some((key, stamp, list.mark(), surfaces))
        } else {
            None
        };

        if let Some(target) = surface_target {
            let clipped = match list.active_clip() {
                Some(c) => c.intersect(rect),
                None => rect,
            };
            if !clipped.is_empty() {
                self.inner.surfaces.borrow_mut().push(SurfaceDraw {
                    rect: clipped,
                    full: rect,
                    order: list.items().len(),
                    target,
                });
            }
        }

        let filter_handle = foreground_filter.and_then(|f| {
            let r = if pushes_transform { paint_bounds } else { rect };
            list.push_filter_begin(r, 0.0, f.blur_px(), f.span_mask())
        });

        let depth = list.clip_depth();

        let (state, _) = self.view_state(id);
        let hovered_subtree = pass.hovered_subtree(id);
        {
            let res = std::panic::catch_unwind(AssertUnwindSafe(|| {
                let mut ctx = PaintCtx {
                    list: &mut *list,
                    text: &mut *text,
                    environment: pass.env,
                    rect,
                    element: id,
                    state,
                    window: self.inner.window.get(),
                    hovered_subtree,
                    runtime: self,
                    shapes: &self.inner.shapes,
                    draw_offset: Vec2::ZERO,
                    offset_stack: Vec::new(),
                };
                v.paint_self_erased(&mut ctx);
            }));
            if res.is_err() {
                self.record_error(
                    id,
                    v.type_name().to_string(),
                    "paint_self panicked".to_string(),
                );
            }
        }
        self.paint_children(
            id,
            acc,
            scale,
            total_transform,
            list,
            text,
            cull,
            pass,
            level + 1,
        );

        {
            let res = std::panic::catch_unwind(AssertUnwindSafe(|| {
                let mut ctx = PaintCtx {
                    list: &mut *list,
                    text: &mut *text,
                    environment: pass.env,
                    rect,
                    element: id,
                    state,
                    window: self.inner.window.get(),
                    hovered_subtree,
                    runtime: self,
                    shapes: &self.inner.shapes,
                    draw_offset: Vec2::ZERO,
                    offset_stack: Vec::new(),
                };
                v.paint_foreground_erased(&mut ctx);
            }));
            if res.is_err() {
                self.record_error(
                    id,
                    v.type_name().to_string(),
                    "paint_foreground panicked".to_string(),
                );
            }
        }
        if let Some(h) = filter_handle {
            list.push_filter_end(h);
        }

        if let Some((key, stamp, mark, surfaces)) = cache
            && text.atlas().epoch() == stamp.text_epoch
            && self.inner.surfaces.borrow().len() == surfaces
            && let Some(captured) = list.suffix(mark)
        {
            pass.session
                .borrow_mut()
                .captures
                .push((key, stamp, captured));
        }

        list.truncate_clips(depth);
        if should_clip {
            list.pop_clip();
        }
        if pushes_opacity {
            list.pop_opacity();
        }
        if pushes_transform {
            list.pop_transform();
        }
    }

    /// Runs `paint_self` for a node whose pixels are fully culled.
    ///
    /// Frame-driven views (a `Presence` completing its exit, a `Portal`
    /// syncing its overlay) do their per-frame work in `paint_self`, so
    /// skipping it for an off-screen node freezes that state. Anything it
    /// draws is rejected by the active clip, so only the side effects remain.
    fn paint_self_culled(
        &self,
        id: ElementId,
        rect: Rect,
        list: &mut RenderList,
        text: &mut TextSystem,
        pass: PaintPass<'_>,
    ) {
        let Some(v) = self.view_rc(id) else { return };
        // Only views that explicitly need per-frame work run their
        // `paint_self` off screen; everything else keeps the culling win.
        if !v.frame_work_when_culled_erased() {
            return;
        }
        let (state, _) = self.view_state(id);
        let hovered_subtree = pass.hovered_subtree(id);
        let res = std::panic::catch_unwind(AssertUnwindSafe(|| {
            let mut ctx = PaintCtx {
                list: &mut *list,
                text: &mut *text,
                environment: pass.env,
                rect,
                element: id,
                state,
                window: self.inner.window.get(),
                hovered_subtree,
                runtime: self,
                shapes: &self.inner.shapes,
                draw_offset: Vec2::ZERO,
                offset_stack: Vec::new(),
            };
            v.paint_self_erased(&mut ctx);
        }));
        if res.is_err() {
            self.record_error(
                id,
                v.type_name().to_string(),
                "paint_self panicked".to_string(),
            );
        }
    }

    fn paint_children(
        &self,
        id: ElementId,
        acc: Vec2,
        scale: f32,
        transform: Transform,
        list: &mut RenderList,
        text: &mut TextSystem,
        cull: CullCtx,
        pass: PaintPass<'_>,
        level: usize,
    ) {
        const INLINE: usize = 16;
        let mut stack = [ElementId {
            index: 0,
            generation: 0,
        }; INLINE];
        let n = {
            let arena = self.inner.arena.borrow();
            let Some(el) = arena.get(id) else { return };
            let n = el.children.len();
            if n <= INLINE {
                stack[..n].copy_from_slice(&el.children);
            }
            n
        };
        if n <= INLINE {
            for c in &stack[..n] {
                self.paint_rec(*c, acc, scale, transform, list, text, cull, pass, level);
            }
        } else {
            // Indexed access: cloning the whole child list here allocated a
            // Vec per frame for every node with more than 16 children.
            for i in 0..n {
                if let Some(c) = self.child_at(id, i) {
                    self.paint_rec(c, acc, scale, transform, list, text, cull, pass, level);
                }
            }
        }
    }

    /// Whether the element has a view, without cloning its `Rc` — the hot
    /// layout loops only need the existence bit.
    fn has_view(&self, id: ElementId) -> bool {
        self.inner
            .arena
            .borrow()
            .get(id)
            .and_then(|e| e.view.as_ref())
            .is_some()
    }

    fn view_rc(&self, id: ElementId) -> Option<Rc<dyn ErasedView>> {
        self.inner.arena.borrow().get(id)?.view.clone()
    }

    fn invalidate_measure_chain(&self, id: ElementId) {
        self.inner.layout_dirty.set(true);
        self.inner
            .layout_epoch
            .set(self.inner.layout_epoch.get().wrapping_add(1));
        let n = self.drop_measure_chain(id);
        if n > 0 {
            let mut s = self.inner.stats.get();
            s.measure_invalidations += u64::from(n);
            self.inner.stats.set(s);
        }
    }

    /// Drops cached measurements for `id` and its ancestors.
    ///
    /// A cached size depends on the children it was computed from, so a change
    /// at `id` invalidates every measurement above it, while siblings keep
    /// theirs. Returns the number of entries invalidated.
    fn drop_measure_chain(&self, id: ElementId) -> u32 {
        let mut measures = self.inner.measures.borrow_mut();
        let arena = self.inner.arena.borrow();
        let mut cur = Some(id);
        let mut n = 0u32;
        while let Some(c) = cur {
            // Clear in place instead of removing the entry: dropping the `Vec`
            // made every rebuilt element allocate a fresh one on the next
            // measure, once per visible cell and frame in an animated scene.
            if let Some(slot) = measure_slot(&mut measures, c)
                && let Some(entries) = slot.entries_get(c)
                && !entries.is_empty()
            {
                entries.clear();
                n += 1;
            }
            cur = arena.get(c).and_then(|e| e.parent);
            if n > 4096 {
                break;
            }
        }
        n
    }

    fn alloc(
        &self,
        value: Rc<dyn ErasedView>,
        parent: Option<ElementId>,
        index: usize,
        key: u64,
    ) -> ElementId {
        let (slot, generation) = { self.inner.arena.borrow_mut().alloc_slot() };
        let id = ElementId {
            index: slot,
            generation,
        };
        // The watcher (an `Rc` + boxed closure) is allocated lazily in
        // `rebind_reads`, only when the element actually reads a signal:
        // purely static trees never allocate one per element.
        {
            let mut arena = self.inner.arena.borrow_mut();
            arena.slots[slot as usize] = Some(Element {
                parent,
                key,
                children: Vec::new(),
                view: Some(value),
                watcher: None,
                reads: ReadSet::empty(),
                dirty: Dirty::empty(),
                revision: 0,
                rect: Cell::new(Rect::ZERO),
                laid_out: Cell::new(true),
                direction: Cell::new(Direction::Ltr),
            });
            if let Some(p) = parent
                && let Some(pe) = arena.get_mut(p)
            {
                let at = index.min(pe.children.len());
                pe.children.insert(at, id);
            }
        }
        let mut s = self.inner.stats.get();
        s.mounts += 1;
        self.inner.stats.set(s);
        id
    }

    fn build_with(&self, el: ElementId, value: Rc<dyn ErasedView>) {
        self.inner.bump_revision(el);
        self.invalidate_measure_chain(el);
        let v = value;

        // The type name is only materialized on the panic paths below;
        // allocating its `String` for every element of a cold mount was
        // pure overhead on the happy path.
        let fail = |rt: &Self| {
            rt.rebind_reads(el, sequoia_reactive::ReadSet::empty());
            rt.truncate_children(el, 0);
            rt.record_error(el, v.type_name().to_string(), "body panicked".to_string());
        };

        let overridden_res =
            std::panic::catch_unwind(AssertUnwindSafe(|| capture_reads(|| v.children_override())));
        let Ok((overridden, override_reads)) = overridden_res else {
            fail(self);
            return;
        };
        if let Some(children) = overridden {
            let reads = match std::panic::catch_unwind(AssertUnwindSafe(|| {
                capture_reads(|| v.call_body())
            })) {
                Ok((_, body_reads)) => override_reads.union(body_reads),
                Err(_) => override_reads,
            };
            self.rebind_reads(el, reads);
            let list = children
                .into_iter()
                .enumerate()
                .map(|(i, av)| (i as u64, av.into_inner()))
                .collect();
            self.reconcile_keyed(el, list);
            return;
        }

        {
            let keyed_res =
                std::panic::catch_unwind(AssertUnwindSafe(|| capture_reads(|| v.keyed_children())));
            let Ok((keyed, reads)) = keyed_res else {
                fail(self);
                return;
            };
            if let Some(children) = keyed {
                let reads = match std::panic::catch_unwind(AssertUnwindSafe(|| {
                    capture_reads(|| v.call_body())
                })) {
                    Ok((_, body_reads)) => reads.union(body_reads),
                    Err(_) => reads,
                };
                self.rebind_reads(el, reads);
                let list = children
                    .into_iter()
                    .map(|(k, av)| (k, av.into_inner()))
                    .collect();
                self.reconcile_keyed(el, list);
                return;
            }
        }

        let is_leaf = match std::panic::catch_unwind(AssertUnwindSafe(|| v.is_leaf())) {
            Ok(b) => b,
            Err(_) => {
                self.record_error(
                    el,
                    v.type_name().to_string(),
                    "is_leaf panicked".to_string(),
                );
                false
            }
        };
        if is_leaf {
            let leaf_res =
                std::panic::catch_unwind(AssertUnwindSafe(|| capture_reads(|| v.call_body())));
            let Ok((_, reads)) = leaf_res else {
                fail(self);
                return;
            };
            self.rebind_reads(el, reads);
            self.truncate_children(el, 0);
            return;
        }

        let body_res =
            std::panic::catch_unwind(AssertUnwindSafe(|| capture_reads(|| v.call_body())));
        let Ok((body, reads)) = body_res else {
            fail(self);
            return;
        };
        self.rebind_reads(el, reads);
        self.reconcile_keyed(el, vec![(0, body.into_inner())]);
    }

    fn reconcile_keyed(&self, parent: ElementId, new: Vec<(u64, Rc<dyn ErasedView>)>) {
        let old: Vec<(u64, ElementId)> = {
            let arena = self.inner.arena.borrow();
            arena
                .get(parent)
                .map(|p| {
                    p.children
                        .iter()
                        .filter_map(|&c| arena.get(c).map(|e| (e.key, c)))
                        .collect()
                })
                .unwrap_or_default()
        };

        // Fresh mount: nothing to reuse or unmount, so skip the key set and
        // bucket map the general path builds per container.
        if old.is_empty() {
            let mut order: Vec<ElementId> = Vec::with_capacity(new.len());
            for (key, view) in new {
                order.push(self.mount_fresh_detached(unwrap_any(view), key));
            }
            self.invalidate_measure_chain(parent);
            self.set_children(parent, order);
            return;
        }

        let new_keys: HashSet<u64> = new.iter().map(|(k, _)| *k).collect();

        for (k, id) in &old {
            if !new_keys.contains(k) {
                self.unmount_subtree(*id);
            }
        }

        let mut buckets: HashMap<u64, Vec<ElementId>> = HashMap::new();
        for (k, id) in old {
            if new_keys.contains(&k) {
                buckets.entry(k).or_default().push(id);
            }
        }
        for ids in buckets.values_mut() {
            ids.reverse();
        }

        let mut order: Vec<ElementId> = Vec::with_capacity(new.len());
        for (key, view) in new {
            let view = unwrap_any(view);
            let reused = buckets.get_mut(&key).and_then(|ids| ids.pop());
            match reused {
                Some(el) => {
                    let same_type = {
                        let arena = self.inner.arena.borrow();
                        arena
                            .get(el)
                            .and_then(|e| e.view.as_ref())
                            .map(|v| v.view_type())
                            == Some(view.view_type())
                    };
                    if same_type {
                        let old_view = self
                            .inner
                            .arena
                            .borrow()
                            .get(el)
                            .and_then(|e| e.view.clone());
                        if let Some(old) = old_view {
                            view.reuse_state_erased(&*old);
                        }
                        if let Some(e) = self.inner.arena.borrow_mut().get_mut(el) {
                            e.key = key;
                            e.view = Some(view);
                        }
                        self.invalidate_measure_chain(el);
                        if let Some(v) = self.view_rc(el) {
                            self.build_with(el, v);
                        }
                        order.push(el);
                    } else {
                        self.unmount_subtree(el);
                        order.push(self.mount_fresh_detached(view, key));
                    }
                }
                None => order.push(self.mount_fresh_detached(view, key)),
            }
        }

        for (_, leftover) in buckets {
            for id in leftover {
                self.unmount_subtree(id);
            }
        }

        self.invalidate_measure_chain(parent);
        self.set_children(parent, order);
    }

    fn mount_fresh_detached(&self, value: Rc<dyn ErasedView>, key: u64) -> ElementId {
        let id = self.alloc(value, None, 0, key);
        if let Some(v) = self.view_rc(id) {
            self.build_with(id, v);
        }
        if let Some(v) = self.view_rc(id)
            && std::panic::catch_unwind(AssertUnwindSafe(|| v.on_mount())).is_err()
        {
            self.record_error(
                id,
                v.type_name().to_string(),
                "on_mount panicked".to_string(),
            );
        }
        self.apply_autofocus(id);
        id
    }

    fn set_children(&self, parent: ElementId, order: Vec<ElementId>) {
        {
            let mut arena = self.inner.arena.borrow_mut();
            for &c in &order {
                if let Some(e) = arena.get_mut(c) {
                    e.parent = Some(parent);
                }
            }
            if let Some(p) = arena.get_mut(parent) {
                p.children = order;
            }
        }
        self.invalidate_measure_chain(parent);
    }

    fn truncate_children(&self, el: ElementId, keep: usize) {
        let doomed: Vec<ElementId> = {
            let arena = self.inner.arena.borrow();
            arena
                .get(el)
                .map(|e| e.children.iter().skip(keep).copied().collect())
                .unwrap_or_default()
        };
        for d in doomed {
            self.unmount_subtree(d);
        }
        if let Some(e) = self.inner.arena.borrow_mut().get_mut(el) {
            e.children.truncate(keep);
        }
    }

    fn rebind_reads(&self, el: ElementId, reads: ReadSet) {
        if let Some(e) = self.inner.arena.borrow_mut().get_mut(el) {
            // A rebuild usually reads the same signals again. Re-binding would
            // scan this element's whole observer list on every signal, so one
            // coarse update of 3000 rows would take O(n^2).
            if e.reads.same_deps(&reads) {
                return;
            }
            if let Some(w) = e.watcher.clone() {
                e.reads.unbind(&w);
            }
            e.reads = reads;
            if !e.reads.is_empty() {
                if e.watcher.is_none() {
                    // First signal read by this element: create its watcher
                    // now instead of at mount (see `alloc`).
                    let weak: Weak<Inner> = Rc::downgrade(&self.inner);
                    e.watcher = Some(Watcher::new(move || {
                        if let Some(inner) = weak.upgrade() {
                            inner.schedule(el);
                        }
                    }));
                }
                if let Some(w) = e.watcher.clone() {
                    e.reads.bind(&w);
                }
            }
        }
    }

    fn unmount_subtree(&self, id: ElementId) {
        // Iterative post-order: `unmount_node` runs for the children first.
        // Deep trees used to overflow the stack while being removed.
        let mut order = Vec::new();
        let mut stack = vec![id];
        while let Some(current) = stack.pop() {
            order.push(current);
            let children: Vec<ElementId> = {
                let arena = self.inner.arena.borrow();
                arena
                    .get(current)
                    .map(|e| e.children.clone())
                    .unwrap_or_default()
            };
            stack.extend(children);
        }
        for current in order.into_iter().rev() {
            self.unmount_node(current);
        }
    }

    fn unmount_node(&self, id: ElementId) {
        self.invalidate_measure_chain(id);
        // The arena slot can be reused, so drop the entry rather than leaving
        // an empty variant list behind for every generation of the slot.
        {
            let mut measures = self.inner.measures.borrow_mut();
            if let Some(slot) = measure_slot(&mut measures, id)
                && let Some(entries) = slot.entries_get(id)
            {
                entries.clear();
            }
        }
        let (parent, slot, view) = {
            let mut arena = self.inner.arena.borrow_mut();
            let Some(e) = arena.get_mut(id) else { return };
            if let Some(w) = e.watcher.take() {
                e.reads.unbind(&w);
            }
            (e.parent, id.index, e.view.take())
        };
        if let Some(v) = view {
            let type_name = v.type_name().to_string();
            if std::panic::catch_unwind(AssertUnwindSafe(|| {
                v.on_unmount();
            }))
            .is_err()
            {
                self.record_error(id, type_name, "on_unmount panicked".to_string());
            }
        }
        if let Some(p) = parent {
            let mut arena = self.inner.arena.borrow_mut();
            if let Some(pe) = arena.get_mut(p)
                && let Some(pos) = pe.children.iter().position(|&c| c == id)
            {
                pe.children.remove(pos);
            }
        }
        {
            let mut measures = self.inner.measures.borrow_mut();
            if let Some(slot) = measure_slot(&mut measures, id)
                && let Some(entries) = slot.entries_get(id)
            {
                entries.clear();
            }
        }
        self.inner
            .live_anims
            .borrow_mut()
            .retain(|(eid, _), _| *eid != id);

        self.inner.states.borrow_mut().remove(&id);
        if let Some(cancels) = self.inner.scoped_cancels.borrow_mut().remove(&id) {
            for cancel in cancels {
                let _ = std::panic::catch_unwind(AssertUnwindSafe(cancel));
            }
        }
        self.inner.layers.borrow_mut().invalidate_element(id.key());
        self.inner.arena.borrow_mut().free_slot(slot);

        let anchored = self.inner.overlays.borrow().anchored_to(id);
        for oid in anchored {
            self.overlay_hide(oid);
        }

        if self
            .inner
            .pending_drag
            .borrow()
            .as_ref()
            .is_some_and(|p| p.source == id)
        {
            self.inner.pending_drag.borrow_mut().take();
        }
        {
            let mut guard = self.inner.active_drag.borrow_mut();
            if let Some(act) = guard.as_mut() {
                if act.source == Some(id) {
                    act.source = None;
                }
                if act.target == Some(id) {
                    act.target = None;
                }
            }
        }
        let mut s = self.inner.stats.get();
        s.unmounts += 1;
        self.inner.stats.set(s);
    }
}

fn shrink_dock_axis(remaining: f32, used: f32) -> f32 {
    if remaining.is_finite() {
        (remaining - used).max(0.0)
    } else {
        remaining
    }
}

fn filled_root_size(style: LayoutStyle, bounds: Size, measured: Size) -> Size {
    Size::new(
        if style.width.is_fit() {
            style.clamp_width(bounds.width)
        } else {
            measured.width
        },
        if style.height.is_fit() {
            style.clamp_height(bounds.height)
        } else {
            measured.height
        },
    )
}

fn unwrap_any(mut v: Rc<dyn ErasedView>) -> Rc<dyn ErasedView> {
    for _ in 0..64 {
        let any: Rc<dyn Any> = v.clone().as_any_rc();
        match any.downcast::<AnyView>() {
            Ok(av) => {
                let inner = av.clone_inner();
                if Rc::ptr_eq(&inner, &v) {
                    return v;
                }
                v = inner;
            }
            Err(_) => return v,
        }
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(index: u32) -> ElementId {
        ElementId {
            index,
            generation: 0,
        }
    }

    #[test]
    fn filled_root_size_stretches_only_fit_axes() {
        let bounds = Size::new(800.0, 600.0);
        let measured = Size::new(120.0, 40.0);
        assert_eq!(
            filled_root_size(LayoutStyle::default(), bounds, measured),
            bounds
        );

        let style = LayoutStyle {
            width: Length::px(120.0),
            height: Length::percent(50.0),
            ..LayoutStyle::default()
        };
        assert_eq!(filled_root_size(style, bounds, measured), measured);

        let capped = LayoutStyle {
            max_width: 400.0,
            max_height: 300.0,
            ..LayoutStyle::default()
        };
        assert_eq!(
            filled_root_size(capped, bounds, measured),
            Size::new(400.0, 300.0)
        );
    }

    #[test]
    fn bounded_column_lays_out_only_visible_rows() {
        struct FixedRow;
        impl View for FixedRow {
            fn body(&self) -> impl View + 'static {
                crate::Unit
            }
            fn layout_style(&self) -> LayoutStyle {
                LayoutStyle {
                    width: Length::Fill(1.0),
                    height: Length::px(20.0),
                    ..LayoutStyle::default()
                }
            }
        }

        let mut col = crate::views::Column::new();
        for _ in 0..3000 {
            col = col.child(FixedRow);
        }
        let rt = Runtime::new();
        rt.mount(col);
        let mut text = TextSystem::new();
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);
        rt.reset_measure_cache_stats();
        rt.layout(bounds, &mut text);

        let (calls, _) = rt.measure_cache_stats();
        assert!(calls < 400, "virtualized layout measured {calls} nodes");
        let root = rt.root().unwrap();
        let last = *rt.children(root).last().unwrap();
        assert!(
            rt.rect_of(last).unwrap().is_empty(),
            "a row past the visible extent was arranged"
        );
    }

    #[test]
    fn paint_dirty_does_not_rebuild_but_layout_dirty_does() {
        let rt = Runtime::new();
        rt.mount(crate::Unit);
        let root = rt.root().unwrap();

        rt.mark_damage(root, Dirty::PAINT);
        assert!(rt.damage_flags().contains(Dirty::PAINT));
        assert!(!rt.damage_flags().needs_layout());
        rt.tick();
        assert_eq!(
            rt.stats().rebuilds,
            0,
            "paint-only damage skips settle rebuild"
        );

        rt.request_rebuild(root);
        rt.tick();
        assert_eq!(rt.stats().rebuilds, 1, "layout damage rebuilds the element");
    }

    #[test]
    fn layout_is_skipped_when_clean_and_reruns_when_dirty() {
        #[derive(Clone)]
        struct Counted(Rc<Cell<u32>>);

        impl View for Counted {
            fn body(&self) -> impl View + 'static {
                crate::Unit
            }

            fn layout_style(&self) -> LayoutStyle {
                self.0.set(self.0.get() + 1);
                LayoutStyle::default()
            }
        }

        let calls = Rc::new(Cell::new(0));
        let rt = Runtime::new();
        rt.mount(Counted(calls.clone()));
        let root = rt.root().unwrap();
        let mut text = TextSystem::new();
        let bounds = Rect::from_xywh(0.0, 0.0, 200.0, 120.0);

        rt.layout(bounds, &mut text);
        let first = calls.get();
        assert!(first > 0);

        rt.layout(bounds, &mut text);
        assert_eq!(calls.get(), first, "clean layout is skipped");

        rt.mark_damage(root, Dirty::PAINT);
        rt.layout(bounds, &mut text);
        assert_eq!(calls.get(), first, "paint damage does not relayout");

        rt.request_rebuild(root);
        rt.tick();
        rt.layout(bounds, &mut text);
        assert!(calls.get() > first, "layout dirty rebuilds and relayouts");

        let second = calls.get();
        rt.layout(Rect::from_xywh(0.0, 0.0, 320.0, 180.0), &mut text);
        assert!(calls.get() > second, "viewport change relayouts");
    }

    #[test]
    fn animated_layout_props_relayout_on_clock_advance() {
        use crate::layout_live::AnimatedSize;
        use crate::live::SignalLiveExt;

        #[derive(Clone)]
        struct AnimatedRoot {
            width: sequoia_reactive::Signal<f32>,
        }

        impl View for AnimatedRoot {
            fn body(&self) -> impl View + 'static {
                AnimatedSize::width(
                    crate::Unit,
                    self.width
                        .clone()
                        .animate(AnimSpec::linear(std::time::Duration::from_secs(10))),
                )
            }
        }

        let width = sequoia_reactive::Signal::new(80.0f32);
        let rt = Runtime::new();
        rt.set_manual_clock(true);
        rt.mount(AnimatedRoot {
            width: width.clone(),
        });
        let root = rt.root().unwrap();
        let child = rt.children(root)[0];
        let mut text = TextSystem::new();
        let bounds = Rect::from_xywh(0.0, 0.0, 400.0, 200.0);

        rt.layout(bounds, &mut text);
        assert!((rt.rect_of(child).unwrap().size.width - 80.0).abs() < 0.01);

        width.set(200.0);
        rt.tick();
        rt.layout(bounds, &mut text);
        let start = rt.rect_of(child).unwrap().size.width;

        rt.advance_for_test(std::time::Duration::from_secs(5));
        rt.layout(bounds, &mut text);
        let mid = rt.rect_of(child).unwrap().size.width;
        assert!(mid > start, "animated width should grow: {start} -> {mid}");
        assert!(mid < 200.0, "animation should still be in flight: {mid}");
    }

    #[test]
    fn animated_frame_keeps_unrelated_measurements() {
        use crate::layout_live::AnimatedSize;
        use crate::live::SignalLiveExt;
        use crate::views::{Column, Text};

        #[derive(Clone)]
        struct Scene {
            width: sequoia_reactive::Signal<f32>,
        }

        impl View for Scene {
            fn body(&self) -> impl View + 'static {
                let mut col = Column::new();
                for i in 0..64 {
                    col = col.child(Text::new(format!("row {i}")));
                }
                col.child(AnimatedSize::width(
                    crate::Unit,
                    self.width
                        .clone()
                        .animate(AnimSpec::linear(std::time::Duration::from_secs(10))),
                ))
            }
        }

        let width = sequoia_reactive::Signal::new(80.0f32);
        let rt = Runtime::new();
        rt.set_manual_clock(true);
        rt.mount(Scene {
            width: width.clone(),
        });
        let mut text = TextSystem::new();
        let bounds = Rect::from_xywh(0.0, 0.0, 400.0, 600.0);
        rt.layout(bounds, &mut text);

        width.set(200.0);
        rt.tick();
        rt.layout(bounds, &mut text);

        rt.reset_measure_cache_stats();
        rt.advance_for_test(std::time::Duration::from_secs(2));
        rt.layout(bounds, &mut text);

        let (calls, hits) = rt.measure_cache_stats();
        assert!(
            hits >= 64,
            "animated frame re-measured the static rows: {calls} calls, {hits} hits"
        );
        let misses = calls - hits;
        assert!(
            misses * 4 <= calls,
            "animated frame missed the measure cache too often: {misses} misses in {calls} probes"
        );
    }

    #[test]
    fn cached_layer_invalidates_when_child_rebuilds() {
        use crate::views::{Cached, Panel};
        use sequoia_core::Color;

        #[derive(Clone)]
        struct ColorBox(Signal<Color>);

        impl View for ColorBox {
            fn body(&self) -> impl View + 'static {
                Panel::new().background(self.0.get()).size(40.0, 30.0)
            }
        }

        let color = Signal::new(Color::RED);
        let rt = Runtime::new();
        rt.mount(Cached::new(ColorBox(color.clone())));
        let mut text = TextSystem::new();
        let bounds = Rect::from_xywh(0.0, 0.0, 200.0, 200.0);
        rt.layout(bounds, &mut text);

        let mut first = RenderList::new();
        rt.paint(&mut first, &mut text);
        assert_eq!(first.quads().next().unwrap().color, Color::RED);

        let mut second = RenderList::new();
        rt.paint(&mut second, &mut text);
        assert_eq!(rt.layer_cache_stats(), (1, 1));

        color.set(Color::BLUE);
        rt.tick();
        rt.layout(bounds, &mut text);
        let mut third = RenderList::new();
        rt.paint(&mut third, &mut text);
        assert_eq!(third.quads().next().unwrap().color, Color::BLUE);
        assert_eq!(rt.layer_cache_stats().1, 2, "signal change misses");
    }

    #[test]
    fn cached_layer_misses_for_another_text_system() {
        use crate::views::{Cached, Panel};

        let rt = Runtime::new();
        rt.mount(Cached::new(
            Panel::new()
                .background(sequoia_core::Color::RED)
                .size(40.0, 30.0),
        ));
        let bounds = Rect::from_xywh(0.0, 0.0, 200.0, 200.0);
        let mut first_text = TextSystem::new();
        rt.layout(bounds, &mut first_text);
        let mut first = RenderList::new();
        rt.paint(&mut first, &mut first_text);
        let mut second = RenderList::new();
        rt.paint(&mut second, &mut first_text);
        assert_eq!(rt.layer_cache_stats(), (1, 1));

        let mut second_text = TextSystem::new();
        let mut third = RenderList::new();
        rt.paint(&mut third, &mut second_text);
        assert_eq!(
            rt.layer_cache_stats(),
            (1, 2),
            "different atlas ids cannot replay cached glyph UVs"
        );
    }

    #[test]
    fn cached_layer_replays_filtered_subtrees() {
        use crate::filter_view::Filtered;
        use crate::views::{Cached, Panel};
        use sequoia_core::Color;
        use sequoia_style::Filter;

        let rt = Runtime::new();
        rt.mount(Cached::new(Filtered::new(
            Panel::new().background(Color::RED).size(40.0, 30.0),
            Filter::blur(8.0),
        )));
        let mut text = TextSystem::new();
        let bounds = Rect::from_xywh(0.0, 0.0, 200.0, 200.0);
        rt.layout(bounds, &mut text);

        let mut first = RenderList::new();
        rt.paint(&mut first, &mut text);
        assert_eq!(rt.layer_cache_stats(), (0, 1), "first pass fills the cache");
        assert_eq!(first.filter_spans().len(), 1);

        let mut second = RenderList::new();
        rt.paint(&mut second, &mut text);
        assert_eq!(
            rt.layer_cache_stats(),
            (1, 1),
            "filtered subtree replays from the layer cache"
        );
        assert_eq!(
            second.filter_spans(),
            first.filter_spans(),
            "filter span survives append with the same absolute range"
        );
    }

    #[test]
    fn cached_layer_replays_until_revision_changes() {
        use crate::views::{Cached, Panel};

        let rt = Runtime::new();
        rt.mount(Cached::new(
            Panel::new()
                .background(sequoia_core::Color::RED)
                .size(40.0, 30.0),
        ));
        let mut text = TextSystem::new();
        rt.layout(Rect::from_xywh(0.0, 0.0, 200.0, 200.0), &mut text);

        let mut first = RenderList::new();
        rt.paint(&mut first, &mut text);
        let (hits, misses) = rt.layer_cache_stats();
        assert_eq!((hits, misses), (0, 1), "first pass fills the cache");

        let mut second = RenderList::new();
        rt.paint(&mut second, &mut text);
        assert_eq!(second.len(), first.len(), "cached output is replayed");
        assert_eq!(rt.layer_cache_stats(), (1, 1), "second pass hits");

        let child = rt.children(rt.root().unwrap())[0];
        rt.mark_damage(child, Dirty::PAINT);
        let mut third = RenderList::new();
        rt.paint(&mut third, &mut text);
        assert_eq!(
            rt.layer_cache_stats(),
            (1, 2),
            "child revision bump invalidates the ancestor layer"
        );
        assert_eq!(third.len(), first.len());
    }

    #[test]
    fn root_fill_stretches_root_to_viewport() {
        let rt = Runtime::new();
        rt.set_root_fill(true);
        rt.mount(crate::Unit);
        let mut text = TextSystem::new();
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);
        rt.layout(bounds, &mut text);
        assert_eq!(rt.rect_of(rt.root().unwrap()).unwrap().size, bounds.size);
    }

    #[test]
    fn text_without_wrap_stays_single_line_at_fractional_scale() {
        use crate::views::Text;

        let mut text = TextSystem::new();
        if text.shape("Hg", 16.0).glyph_count() == 0 {
            eprintln!("skip: no fonts in environment");
            return;
        }
        text.set_scale_factor(1.5);
        let content = "Dark Theme";

        for i in 16..=48 {
            let size = i as f32 * 0.5;
            let expected = text.shape(content, size).height();
            let rt = Runtime::new();
            rt.mount(Text::new(content).size(size));
            rt.layout(Rect::from_xywh(0.0, 0.0, 400.0, 400.0), &mut text);
            let height = rt.rect_of(rt.root().unwrap()).unwrap().size.height;
            assert!(
                (height - expected).abs() < 0.01,
                "non-wrapped text at size {size} measured {height}, expected {expected}"
            );
        }

        let multiline = text.shape("one\ntwo", 16.0);
        let rt = Runtime::new();
        rt.mount(Text::new("one\ntwo").size(16.0));
        rt.layout(Rect::from_xywh(0.0, 0.0, 400.0, 400.0), &mut text);
        let height = rt.rect_of(rt.root().unwrap()).unwrap().size.height;
        assert!((height - multiline.height()).abs() < 0.01);
        assert!(height > text.shape("one", 16.0).height() * 1.5);
    }

    #[test]
    fn text_auto_wrap_uses_own_width_line_height_and_max_lines() {
        use crate::views::Text;

        let mut text = TextSystem::new();
        if text.shape("Hg", 16.0).glyph_count() == 0 {
            eprintln!("skip: no fonts in environment");
            return;
        }
        let content = "one two three four five six seven eight nine ten";

        let mut measure = |view: Text| {
            let rt = Runtime::new();
            rt.mount(view);
            rt.layout(Rect::from_xywh(0.0, 0.0, 400.0, 400.0), &mut text);
            let rect = rt.rect_of(rt.root().unwrap()).unwrap();
            rect.size
        };

        let normal = measure(Text::new(content).size(16.0).width(80.0).wrap());
        let tall = measure(
            Text::new(content)
                .size(16.0)
                .width(80.0)
                .wrap()
                .line_height(2.0),
        );
        let limited = measure(
            Text::new(content)
                .size(16.0)
                .width(80.0)
                .wrap()
                .line_height(2.0)
                .max_lines(2),
        );

        assert!(normal.width <= 80.5, "width: {}", normal.width);
        assert!(normal.height > 16.0, "wrapped: {}", normal.height);
        assert!(tall.height > normal.height + 8.0);
        assert!(limited.height < tall.height);
        assert!(limited.height <= 64.5, "limited: {}", limited.height);
    }

    #[test]
    fn rich_text_auto_wrap_uses_own_width_line_height_and_max_lines() {
        use crate::rich_text::RichText;
        use sequoia_text::TextSpan;

        let mut text = TextSystem::new();
        if text.shape("Hg", 16.0).glyph_count() == 0 {
            eprintln!("skip: no fonts in environment");
            return;
        }
        let content = "one two three four five six seven eight nine ten";
        let spans = || vec![TextSpan::new(content)];

        let mut measure = |view: RichText| {
            let rt = Runtime::new();
            rt.mount(view);
            rt.layout(Rect::from_xywh(0.0, 0.0, 400.0, 400.0), &mut text);
            let rect = rt.rect_of(rt.root().unwrap()).unwrap();
            rect.size
        };

        let normal = measure(RichText::new(spans()).size(16.0).width(80.0).wrap());
        let tall = measure(
            RichText::new(spans())
                .size(16.0)
                .width(80.0)
                .wrap()
                .line_height(2.0),
        );
        let limited = measure(
            RichText::new(spans())
                .size(16.0)
                .width(80.0)
                .wrap()
                .line_height(2.0)
                .max_lines(2),
        );

        assert!(normal.width <= 80.5, "width: {}", normal.width);
        assert!(normal.height > 16.0, "wrapped: {}", normal.height);
        assert!(tall.height > normal.height + 8.0);
        assert!(limited.height < tall.height);
        assert!(limited.height <= 64.5, "limited: {}", limited.height);
    }

    #[test]
    fn row_baseline_aligns_text_first_baselines() {
        use crate::views::{Row, Text};

        let rt = Runtime::new();
        rt.mount(
            Row::new()
                .align_items(Align::Baseline)
                .child(Text::new("Big").size(40.0))
                .child(Text::new("small").size(12.0)),
        );
        let mut text = TextSystem::new();
        rt.layout(Rect::from_xywh(0.0, 0.0, 400.0, 200.0), &mut text);
        let root = rt.root().unwrap();
        let children = rt.children(root);
        let big = rt.rect_of(children[0]).unwrap();
        let small = rt.rect_of(children[1]).unwrap();
        let big_baseline = big.top() + text.shape("Big", 40.0).first_baseline();
        let small_baseline = small.top() + text.shape("small", 12.0).first_baseline();
        assert!(
            (big_baseline - small_baseline).abs() < 0.5,
            "baselines: {big_baseline} vs {small_baseline}"
        );
        assert!(small.top() > big.top(), "smaller text is pushed down");
    }

    #[test]
    fn clock_advances_exactly_in_manual_mode() {
        let rt = Runtime::new();
        rt.set_manual_clock(true);
        rt.advance_for_test(std::time::Duration::from_millis(500));
        assert!((rt.elapsed_secs() - 0.5).abs() < 1e-6);
        assert!((rt.frame_dt_secs() - 0.5).abs() < 1e-6);

        rt.set_animation_speed(2.0);
        rt.advance_for_test(std::time::Duration::from_millis(250));
        assert!((rt.elapsed_secs() - 1.0).abs() < 1e-6);
        assert!((rt.frame_dt_secs() - 0.5).abs() < 1e-6);
    }

    #[test]
    fn reduced_motion_freezes_the_shared_clock() {
        let rt = Runtime::new();
        rt.set_manual_clock(true);
        rt.set_reduced_motion(true);
        rt.advance_for_test(std::time::Duration::from_millis(500));
        assert_eq!(rt.elapsed_secs(), 0.0);
        assert_eq!(rt.frame_dt_secs(), 0.0);
    }

    #[test]
    fn live_anims_are_evicted_with_their_elements() {
        let rt = Runtime::new();
        rt.mount(crate::Unit);
        let root = rt.root().unwrap();
        let spec = AnimSpec::FAST;
        rt.live_f32(root, Prop::OPACITY, 1.0, Some(&spec), None);
        assert_eq!(rt.live_anim_count(), 1);

        rt.live_f32(id(9999), Prop::OPACITY, 1.0, Some(&spec), None);
        assert_eq!(rt.live_anim_count(), 2);
        let mut list = RenderList::default();
        let mut text = TextSystem::new();
        rt.paint(&mut list, &mut text);
        assert_eq!(rt.live_anim_count(), 1, "detached element evicted on paint");

        rt.mount(crate::Unit);
        assert_eq!(rt.live_anim_count(), 0, "unmount evicts animations");
    }

    #[test]
    fn with_state_allows_reentrant_access() {
        let rt = Runtime::new();
        let (a, b) = (id(0), id(1));
        rt.with_state::<u32, _>(a, |x| *x += 1);
        let out = rt.with_state::<u32, _>(a, |x| {
            *x += 10;
            let inner = rt.with_state::<String, _>(b, |s| {
                s.push_str("inner");
                s.clone()
            });
            format!("{x}:{inner}")
        });
        assert_eq!(out, "11:inner");
        assert_eq!(rt.with_state::<u32, _>(a, |x| *x), 11);
        assert_eq!(rt.state_count(), 2);
        assert!(rt.has_state(a) && rt.has_state(b));
    }

    #[test]
    fn with_state_survives_panic_and_keeps_slot() {
        let rt = Runtime::new();
        let a = id(0);
        rt.with_state::<u32, _>(a, |x| *x = 7);
        let hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let r = std::panic::catch_unwind(AssertUnwindSafe(|| {
            rt.with_state::<u32, _>(a, |x| {
                *x = 99;
                panic!("boom");
            });
        }));
        std::panic::set_hook(hook);
        assert!(r.is_err(), "panic went through with_state");
        assert_eq!(
            rt.with_state::<u32, _>(a, |x| *x),
            99,
            "the slot is back after the panic"
        );
        assert_eq!(rt.state_count(), 1);
    }

    #[test]
    fn rtl_mirrors_child_placement_and_swaps_padding() {
        #[derive(Clone)]
        struct Fixed(f32);

        impl View for Fixed {
            fn body(&self) -> impl View + 'static {
                crate::Unit
            }

            fn layout_style(&self) -> LayoutStyle {
                LayoutStyle {
                    width: Length::px(self.0),
                    height: Length::px(10.0),
                    ..LayoutStyle::default()
                }
            }
        }

        let rt = Runtime::new();
        rt.set_root_fill(true);
        rt.mount(
            crate::views::Row::new()
                .padding_left(10.0)
                .child(Fixed(30.0))
                .child(Fixed(50.0)),
        );
        let mut text = TextSystem::new();
        let bounds = Rect::from_xywh(0.0, 0.0, 200.0, 50.0);
        rt.layout(bounds, &mut text);
        let root = rt.root().unwrap();
        let kids = rt.children(root);
        let ltr: Vec<Rect> = kids.iter().map(|k| rt.rect_of(*k).unwrap()).collect();
        assert!((ltr[0].left() - 10.0).abs() < 0.01);
        assert!((ltr[1].left() - 40.0).abs() < 0.01);

        rt.set_direction(Direction::Rtl);
        rt.layout(bounds, &mut text);
        let rtl: Vec<Rect> = kids.iter().map(|k| rt.rect_of(*k).unwrap()).collect();
        // `padding_left` becomes the right padding, and the first child sits
        // at the right edge of the content box.
        assert!((rtl[0].left() - 160.0).abs() < 0.01, "{rtl:?}");
        assert!((rtl[1].left() - 110.0).abs() < 0.01, "{rtl:?}");
    }
}
