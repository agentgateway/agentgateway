// Embed params, read once and kept for the session since router navigation drops them:
// `?qs_only=true` shows only the Quickstart, `?mock=true` uses the in-browser backend, `?theme=light|dark`.
const storageKey = 'agentgateway.quickstart.embed.params';

type EmbedParams = { qsOnly: boolean; mock: boolean; theme?: 'light' | 'dark' };

function readParams(): EmbedParams {
	let stored: Partial<EmbedParams> = {};
	try {
		stored = JSON.parse(sessionStorage.getItem(storageKey) ?? '{}');
	} catch {}
	if (typeof window === 'undefined') return { qsOnly: false, mock: false };
	const query = new URLSearchParams(window.location.search);
	const flag = (name: string, fallback?: boolean) =>
		query.has(name) ? query.get(name) === 'true' : Boolean(fallback);
	const theme = query.get('theme') ?? stored.theme;
	const params: EmbedParams = {
		qsOnly: flag('qs_only', stored.qsOnly),
		mock: flag('mock', stored.mock),
		theme: theme === 'light' || theme === 'dark' ? theme : undefined
	};
	try {
		sessionStorage.setItem(storageKey, JSON.stringify(params));
	} catch {}
	return params;
}

const params = readParams();

export function isQuickstartOnly() {
	return params.qsOnly;
}

export function isMockBackend() {
	return params.mock;
}

export function embedTheme() {
	return params.theme;
}
