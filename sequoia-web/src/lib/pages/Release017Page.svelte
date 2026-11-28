<script>
	import DocsTopBar from '../components/DocsTopBar.svelte';
	import DocsFooter from '../components/DocsFooter.svelte';
	import CodeBlock from '../components/CodeBlock.svelte';
	import { nav } from '../navigation.svelte.js';

	const BOOK = 'https://nurt-studio.github.io/Sequoia-UI/';

	const ashDepthHtml = `<span class="kw">use</span> sequoia_ui::platform::&#123;AshFrame, AshSurface, AshSurfaceRenderer&#125;;

<span class="kw">impl</span> AshSurfaceRenderer <span class="kw">for</span> Scene3D &#123;
    <span class="kw">fn</span> <span class="fn">render</span>(&amp;<span class="kw">mut</span> self, frame: &amp;<span class="kw">mut</span> AshFrame&lt;'_&gt;) &#123;
        <span class="cm">// Cached surfaces expose a D32_SFLOAT image for this frame.</span>
        <span class="kw">let</span> depth = frame.depth;
        <span class="cm">// A render pass with a depth attachment needs a matching state.</span>
        <span class="kw">let</span> depth_state = ash::vk::PipelineDepthStencilStateCreateInfo::default()
            .depth_test_enable(<span class="kw">true</span>)
            .depth_write_enable(<span class="kw">true</span>)
            .depth_compare_op(ash::vk::CompareOp::LESS_OR_EQUAL);

        <span class="cm">// Build the pipeline against frame.render_pass, then draw into</span>
        <span class="cm">// frame.region with frame.command_buffer.</span>
        <span class="kw">let</span> _ = (depth, depth_state);
    &#125;
&#125;

<span class="kw">let</span> viewport = AshSurface::new(Scene3D::default())
    .background(PANEL)
    .radius(<span class="num">12.0</span>)
    .flex(<span class="num">1.0</span>);`;

	const uiScaleHtml = `<span class="kw">use</span> sequoia_ui::platform::&#123;set_ui_scale, ui_scale&#125;;

<span class="cm">// Applied on the next frame: layout and glyphs use the combined scale.</span>
set_ui_scale(<span class="num">1.25</span>);
assert_eq!(ui_scale(), <span class="num">1.25</span>);

<span class="cm">// Values outside 0.5..=3.0 are clamped; non-finite values are ignored.</span>
set_ui_scale(<span class="num">4.0</span>);
assert_eq!(ui_scale(), <span class="num">3.0</span>);`;

	const hitTestHtml = `<span class="kw">impl</span> View <span class="kw">for</span> SplitPanel &#123;
    <span class="kw">fn</span> <span class="fn">hit_test_self</span>(&amp;self, pos: Point, rect: Rect) -&gt; <span class="kw">bool</span> &#123;
        <span class="kw">let</span> content = self.content_rect(rect);
        <span class="kw">let</span> (lo, hi) = self.handle_range(content);
        <span class="kw">let</span> p = self.axis_pos(pos.x, pos.y);
        p &gt;= lo - GRAB_PAD &amp;&amp; p &lt;= hi + GRAB_PAD
    &#125;

    <span class="kw">fn</span> <span class="fn">hit_test_self_only</span>(&amp;self) -&gt; <span class="kw">bool</span> &#123;
        <span class="kw">true</span>
    &#125;
&#125;`;

	const styledDocHtml = `<span class="kw">use</span> sequoia_ui::prelude::*;

<span class="kw">let</span> doc = StyledDoc &#123;
    text: <span class="str">"Release 0.1.7 is ready"</span>.to_string(),
    spans: <span class="fn">vec!</span>[
        StyledSpan::new(<span class="num">0</span>, <span class="num">7</span>, SpanAttr::bold()),
        StyledSpan::new(
            <span class="num">8</span>,
            <span class="num">13</span>,
            SpanAttr::link(<span class="str">"https://github.com/Nurt-studio/Sequoia-UI"</span>),
        ),
    ],
&#125;;

<span class="kw">let</span> editor = TextArea::new_styled(Signal::new(doc))
    .soft_wrap(<span class="kw">true</span>)
    .min_height(<span class="num">120.0</span>);`;

	const seqGlobalsHtml = `<span class="cm">// Typed constants can live in an imported file.</span>
<span class="kw">global</span> Palette &#123;
  BG_PRIM: Color = #262626
  BCOLOR: Color = #2B2B2B
&#125;

<span class="cm">// Top-level styles are collected into the app.</span>
<span class="kw">style</span> MenuButton: Button &#123;
  background: #00000000,
  hover: Palette.BCOLOR,
&#125;

<span class="kw">app</span> Demo &#123;
  title: <span class="str">"Demo"</span>
  size: (<span class="num">960</span>, <span class="num">640</span>)

  <span class="kw">window</span> Main &#123;
    <span class="fn">Button</span>(<span class="str">"Open"</span>, style: MenuButton)
  &#125;
&#125;`;

	const dndHtml = `<span class="kw">let</span> over = Signal::new(<span class="kw">false</span>);

<span class="kw">let</span> column = Droppable::new(
    Container::new()
        .child(list)
        .padding(<span class="num">6.0</span>)
        .background(over.map_live(|over| <span class="kw">if</span> *over &#123; HOVER &#125; <span class="kw">else</span> &#123; PANEL &#125;)),
    move |id: u64, pos: DropPosition| &#123;
        <span class="cm">// Move the card into this column at pos.insertion_index(..).</span>
    &#125;,
)
.highlight(over)
.on_enter(|| status.set(<span class="str">"Doing"</span>))
.on_leave(|| status.set(<span class="str">"Drop a card on a column"</span>));`;
</script>

<DocsTopBar version="0.1.7" />

<article class="release">
	<a
		class="back"
		href="/"
		onclick={(e) => {
			e.preventDefault();
			nav.page = 'blog';
		}}>← All release notes</a
	>

	<header class="release-head">
		<div class="meta">
			<span class="tag">Release</span>
			<span class="version">v0.1.7</span>
			<span class="date">November 28, 2026</span>
		</div>
		<h1>Depth on GPU surfaces, richer text, and .seq constants</h1>
		<p class="lede">
			<strong>0.1.7</strong> gives cached Ash surfaces a depth attachment and exposes the device
			handles a custom renderer needs. It also adds live UI scaling, self-only hit testing,
			styled documents in <strong>TextArea</strong>, global constants and top-level styles in
			<strong>.seq</strong>, and a drag-and-drop task board example.
		</p>
	</header>

	<div class="callout">
		<strong>Ash is still experimental</strong>
		The wgpu backend remains the default. Select the Ash backend with
		<span class="inline-code">SEQUOIA_RENDER_BACKEND=ash</span> or
		<span class="inline-code">RenderBackend::VulkanAsh</span>.
	</div>

	<h2>What 0.1.7 adds</h2>
	<ul>
		<li>
			<strong>Depth on cached Ash surfaces.</strong> Each cached
			<span class="inline-code">AshSurface</span> target now owns a
			<span class="inline-code">D32_SFLOAT</span> image and a dedicated depth render pass.
			<span class="inline-code">AshFrame</span> exposes the depth view, the instance, the
			physical device and the memory properties, so custom renderers can create depth-tested
			pipelines.
		</li>
		<li>
			<strong>Stable Ash surface lifecycle.</strong> Direct surfaces are cleared to their own
			background before the callback, so a resize no longer leaves black strips. The swapchain
			is sized from the requested extent, offscreen textures for dead views are evicted, and
			engine pipeline state is rebound after a direct surface.
		</li>
		<li>
			<strong>Live UI scale.</strong> <span class="inline-code">set_ui_scale</span> and
			<span class="inline-code">ui_scale</span> apply a 0.5–3.0 multiplier on top of the window
			DPI. Layout and glyph rasterization pick it up on the next frame, so zoom controls do not
			need a new window.
		</li>
		<li>
			<strong>Self-only hit testing.</strong> <span class="inline-code">View::hit_test_self</span>
			and <span class="inline-code">hit_test_self_only</span> let a container claim pointer input
			on its own sub-region without taking hits from children;
			<span class="inline-code">VisualState::hover_self</span> reflects that hit.
			<span class="inline-code">SplitPanel</span> uses it for its handle.
		</li>
		<li>
			<strong>Styled documents in TextArea.</strong>
			<span class="inline-code">TextArea::new_styled</span> takes a
			<span class="inline-code">Signal&lt;StyledDoc&gt;</span> and paints each row through the
			rich-span shaper, so bold, italic, underline, strike, colors, code and links survive
			editing. <span class="inline-code">SpanAttr</span>,
			<span class="inline-code">StyledSpan</span> and <span class="inline-code">StyledDoc</span>
			are in the prelude.
		</li>
		<li>
			<strong>Global constants and top-level styles in .seq.</strong>
			<span class="inline-code">global</span> blocks declare typed
			<span class="inline-code">Color</span>/<span class="inline-code">String</span>/<span class="inline-code">Int</span>/<span class="inline-code">Float</span>/<span class="inline-code">Bool</span> constants;
			<span class="inline-code">style</span> blocks can live at file top level and can use
			constants from imported files.
		</li>
		<li>
			<strong>A drag-and-drop task board.</strong> The new
			<span class="inline-code">drag_and_drop</span> example wires
			<span class="inline-code">Draggable</span>, <span class="inline-code">Droppable</span>,
			enter/leave hooks, target highlighting and a preview overlay into three columns. Drops now
			land on the highlighted target, and enter/leave fire once per edge.
		</li>
		<li>
			<strong>Smaller fixes.</strong> Glyph Y is rounded instead of truncated for the integer
			cache key; runtime diagnostics keep their em dashes;
			<span class="inline-code">measure_node</span>/<span class="inline-code">arrange_node</span>
			are exposed; image creation cleans up on allocation failure.
		</li>
	</ul>

	<h2>Depth-tested GPU surfaces</h2>
	<p>
		The experimental Ash backend already embedded a Vulkan render pass inside a view. 0.1.7 adds
		the piece 3D scenes need: a depth attachment. Cached surfaces get a
		<span class="inline-code">D32_SFLOAT</span> image, and
		<span class="inline-code">AshFrame</span> exposes it as
		<span class="inline-code">depth</span> together with the instance, physical device and memory
		properties. Direct surfaces skip the depth image but are cleared to their background before
		the callback.
	</p>
	<p>
		Pipelines recorded against <span class="inline-code">frame.render_pass</span> must declare a
		compatible depth-stencil state. The
		<span class="inline-code">surface_3d</span> example rebuilds its pipeline per render pass and
		works on both backends.
	</p>
	<CodeBlock lang="Rust" code={ashDepthHtml} />
	<p class="note">
		Run <span class="inline-code">SEQUOIA_RENDER_BACKEND=ash cargo run -p sequoia-ui --example
		surface_3d</span> for the 3D reproduction case. The wgpu backend is unchanged.
	</p>

	<h2>Live UI scale</h2>
	<p>
		<span class="inline-code">App::scale_factor</span> still fixes the window DPI at creation.
		The new <span class="inline-code">set_ui_scale</span> adds a live multiplier on top of it:
		layout divides physical pixels by <span class="inline-code">window scale × ui scale</span>,
		and the text engine rasterizes glyphs at the combined factor. Apps using
		<span class="inline-code">RedrawMode::OnDemand</span> should request a redraw after changing
		it.
	</p>
	<CodeBlock lang="Rust" code={uiScaleHtml} />

	<h2>Self-only hit testing</h2>
	<p>
		Some containers need pointer input on a narrow part of their own rect without stealing hits
		from the content around it. <span class="inline-code">View::hit_test_self</span> answers for
		the view itself, <span class="inline-code">hit_test_self_only</span> makes the runtime stop
		after that answer, and <span class="inline-code">VisualState::hover_self</span> tells the
		painter whether the pointer is over the view rather than a child. This is what lets
		<span class="inline-code">SplitPanel</span> show the resize cursor only on its handle.
	</p>
	<CodeBlock lang="Rust" code={hitTestHtml} />

	<h2>Styled documents in TextArea</h2>
	<p>
		<span class="inline-code">TextArea</span> previously accepted plain
		<span class="inline-code">Signal&lt;String&gt;</span> values. It now also accepts a
		<span class="inline-code">Signal&lt;StyledDoc&gt;</span> through
		<span class="inline-code">new_styled</span>. Rows are shaped with the rich-span path, so
		inline attributes stay attached while the user types, selects and edits. The buffer types are
		re-exported from <span class="inline-code">sequoia-ui::prelude</span>.
	</p>
	<CodeBlock lang="Rust" code={styledDocHtml} />

	<h2>Constants and styles in .seq</h2>
	<p>
		<span class="inline-code">global</span> blocks group named constants with an explicit type.
		The parser checks the literal against the type, duplicate names are reported, and imported
		groups resolve before attributes are lowered. Top-level
		<span class="inline-code">style</span> declarations are collected into the app, so shared
		component styles can live next to the constants they reference.
	</p>
	<CodeBlock lang="Seq" code={seqGlobalsHtml} />
	<p class="note">
		Existing <span class="inline-code">.seq</span> files parse unchanged; both additions are
		opt-in.
	</p>

	<h2>A drag-and-drop task board</h2>
	<p>
		The new <span class="inline-code">drag_and_drop</span> example builds a three-column board
		with card reordering, a preview that follows the pointer, and target highlighting. The
		runtime now notifies <span class="inline-code">on_enter</span> and
		<span class="inline-code">on_leave</span> once per edge and runs the drop on the target that
		is actually highlighted.
	</p>
	<CodeBlock lang="Rust" code={dndHtml} />
	<p class="note">
		Run <span class="inline-code">cargo run --example drag_and_drop -p sequoia-ui</span> to try
		it.
	</p>

	<h2>Fixes and smaller changes</h2>
	<ul>
		<li>
			The Ash swapchain is sized from the requested extent instead of the lagging
			<span class="inline-code">current_extent</span>, which removes stretched rows and black
			strips during live resizes.
		</li>
		<li>
			Offscreen surface textures for views that no longer exist are evicted before they exhaust
			the descriptor pool.
		</li>
		<li>
			Glyph Y is rounded rather than truncated when building the integer cache key, removing a
			one-pixel baseline drift on some scales.
		</li>
		<li>
			Runtime diagnostics keep their em dashes, and
			<span class="inline-code">measure_node</span>/<span class="inline-code">arrange_node</span>
			are public.
		</li>
		<li>
			Image creation now destroys the image when memory allocation fails instead of leaking it.
		</li>
	</ul>

	<h2>Upgrade notes</h2>
	<ul>
		<li>
			<span class="inline-code">AshFrame</span> gained public fields
			(<span class="inline-code">depth</span>, <span class="inline-code">instance</span>,
			<span class="inline-code">physical_device</span>,
			<span class="inline-code">memory_properties</span>). Existing
			<span class="inline-code">AshSurfaceRenderer</span> implementations keep compiling.
		</li>
		<li>
			Pipelines used with cached Ash surfaces must declare a depth-stencil state compatible with
			the <span class="inline-code">D32_SFLOAT</span> attachment.
		</li>
		<li>
			<span class="inline-code">set_ui_scale</span> is additive;
			<span class="inline-code">App::scale_factor</span> still sets the initial window DPI.
		</li>
		<li>
			<span class="inline-code">TextArea::new_styled</span> is additive;
			<span class="inline-code">TextArea::new</span> still takes
			<span class="inline-code">Signal&lt;String&gt;</span>.
		</li>
		<li>
			<span class="inline-code">.seq</span> globals and top-level styles are additive, and the
			wgpu backend and <span class="inline-code">WgpuSurface</span> API are unchanged.
		</li>
	</ul>

	<div class="release-nav">
		<a
			class="release-nav-card"
			href="/"
			onclick={(e) => {
				e.preventDefault();
				nav.page = 'release-0.1.6';
			}}
		>
			<span class="label">← Previous</span>
			<span class="title">0.1.6 release notes</span>
		</a>
		<a
			class="release-nav-card next"
			href={`${BOOK}guides/gpu-surfaces.html`}
			target="_blank"
			rel="noreferrer"
		>
			<span class="label">Next →</span>
			<span class="title">Embedded GPU surfaces guide</span>
		</a>
	</div>
</article>

<DocsFooter />

<style>
	.release {
		max-width: 860px;
		margin: 0 auto;
		padding: var(--space-7) var(--space-6) var(--space-8);
	}

	.back {
		display: inline-block;
		margin-bottom: var(--space-6);
		font-size: var(--text-sm);
		font-weight: 600;
		color: #777;
		text-decoration: none;
		transition: color 0.2s;
	}
	.back:hover {
		color: var(--accent);
	}

	.meta {
		display: flex;
		align-items: center;
		flex-wrap: wrap;
		gap: var(--space-3);
		margin-bottom: var(--space-4);
	}
	.tag {
		font-size: var(--text-xs);
		font-weight: 700;
		color: var(--accent);
		background: rgba(230, 57, 30, 0.08);
		padding: var(--space-1) var(--space-3);
		border-radius: 20px;
		text-transform: uppercase;
		letter-spacing: 0.04em;
	}
	.version {
		font-family: var(--font-mono);
		font-size: var(--text-xs);
		font-weight: 700;
		color: #555;
		background: #eee;
		padding: var(--space-1) var(--space-2);
		border-radius: 6px;
	}
	.date {
		font-size: var(--text-xs);
		font-weight: 500;
		color: #999;
	}

	.release-head h1 {
		font-size: var(--text-5xl);
		font-weight: 800;
		letter-spacing: var(--tracking-tighter);
		line-height: var(--leading-tight);
		margin-bottom: var(--space-4);
		text-wrap: balance;
	}
	.lede {
		font-size: var(--text-lg);
		line-height: var(--leading-normal);
		color: #555;
	}
	.lede strong {
		color: var(--fg);
	}

	.release h2 {
		font-size: var(--text-2xl);
		font-weight: 700;
		letter-spacing: var(--tracking-tight);
		line-height: var(--leading-snug);
		margin-top: var(--space-7);
		margin-bottom: var(--space-4);
		padding-bottom: var(--space-3);
		border-bottom: 1px solid #e5e5e7;
		text-wrap: balance;
	}
	.release p {
		font-size: var(--text-base);
		line-height: var(--leading-relaxed);
		color: #444;
		margin-bottom: var(--space-5);
	}
	.release ul {
		margin-bottom: var(--space-5);
		padding-left: var(--space-5);
	}
	.release li {
		font-size: var(--text-base);
		line-height: var(--leading-relaxed);
		color: #444;
		margin-bottom: var(--space-3);
	}
	.release li::marker {
		color: var(--accent);
	}
	.release li strong {
		color: var(--fg);
	}

	.inline-code {
		background: #eee;
		padding: 2px 7px;
		border-radius: 5px;
		font-family: var(--font-mono);
		font-size: 0.875em;
		color: #e6391e;
		font-weight: 500;
		overflow-wrap: anywhere;
	}

	.note {
		font-size: var(--text-sm) !important;
		color: #777 !important;
	}

	.callout {
		padding: var(--space-5);
		border-radius: 10px;
		border: 1px solid rgba(126, 200, 227, 0.3);
		background: rgba(126, 200, 227, 0.1);
		color: #2a7a8c;
		font-size: var(--text-sm);
		line-height: var(--leading-normal);
		margin: var(--space-6) 0;
	}
	.callout strong {
		display: block;
		margin-bottom: 4px;
		font-weight: 700;
		color: #1f5f6d;
	}

	.release-nav {
		display: flex;
		gap: var(--space-4);
		margin-top: var(--space-8);
		padding-top: var(--space-6);
		border-top: 1px solid #e5e5e7;
	}
	.release-nav-card {
		flex: 1;
		display: flex;
		flex-direction: column;
		gap: var(--space-1);
		padding: var(--space-5);
		background: #fff;
		border: 1px solid #e5e5e7;
		border-radius: 12px;
		text-decoration: none;
		transition:
			border-color 0.2s,
			box-shadow 0.2s;
	}
	.release-nav-card:hover {
		border-color: var(--accent);
		box-shadow: 0 4px 12px rgba(230, 57, 30, 0.08);
	}
	.release-nav-card .label {
		font-size: var(--text-xs);
		font-weight: 500;
		color: #999;
	}
	.release-nav-card .title {
		font-size: var(--text-base);
		font-weight: 700;
		color: var(--fg);
	}
	.release-nav-card.next {
		text-align: right;
	}

	@media (max-width: 768px) {
		.release {
			padding: var(--space-6) var(--space-4) var(--space-7);
		}
		.release-head h1 {
			font-size: var(--text-3xl);
		}
		.release-nav {
			flex-direction: column;
		}
		.release-nav-card.next {
			text-align: left;
		}
	}
</style>
