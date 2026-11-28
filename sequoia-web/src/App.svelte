<script>
	import './app.css';
	import { nav } from './lib/navigation.svelte.js';
	import HomePage from './lib/pages/HomePage.svelte';
	import DocsPage from './lib/pages/DocsPage.svelte';
	import BlogPage from './lib/pages/BlogPage.svelte';
	import Release016Page from './lib/pages/Release016Page.svelte';
	import Release017Page from './lib/pages/Release017Page.svelte';

	$effect(() => {
		void nav.page;
		if (typeof window !== 'undefined') window.scrollTo(0, 0);
	});
</script>

{#if nav.page === 'home'}
	<HomePage />
{:else if nav.page === 'docs'}
	<DocsPage />
{:else if nav.page === 'blog'}
	<BlogPage />
{:else if nav.page === 'release-0.1.6'}
	<Release016Page />
{:else if nav.page === 'release-0.1.7'}
	<Release017Page />
{/if}