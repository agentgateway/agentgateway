// The demo's router puts the entire page URL after the first #. Drawers and
// filters own the query and fragment inside that URL, just as in standalone mode.
export function demoLocation() {
	return new URL(window.location.hash.slice(1) || '/', 'https://demo.invalid');
}

export function demoNavigate(mode: 'pushState' | 'replaceState', target: string) {
	const url = new URL(target, demoLocation());
	History.prototype[mode].call(
		window.history,
		window.history.state,
		'',
		`${window.location.href.split('#')[0]}#${url.pathname}${url.search}${url.hash}`
	);
}
