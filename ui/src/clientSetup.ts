export const clientCallbacks = {
	codexAndOpenCode: { name: 'Codex CLI and OpenCode', port: 43127, path: '/callback' },
	claudeCode: { name: 'Claude Code', port: 53180, path: '/gateway-sign-in/callback' },
	claudeDesktop: { name: 'Claude Desktop', port: 53181, path: '/callback' },
	agentDesktop: { name: 'AgentDesktop', port: 51327, path: '/callback' }
};

export function callbackUrl({ port, path }: { port: number; path: string }) {
	return `http://127.0.0.1:${port}${path}`;
}

export function clientUrlError(value: string): string | undefined {
	if (!/^https?:\/\//i.test(value)) return 'Start the URL with http:// or https://.';
	if (/\s/.test(value)) return 'Remove spaces from the URL.';
	if (/[\\$"'`]/.test(value))
		return 'Remove backslashes, dollar signs, quotes or backticks from the URL.';
	if (value.includes('?')) return 'Remove the query string from the URL.';
	if (value.includes('#')) return 'Remove the fragment from the URL.';
	try {
		const url = new URL(value);
		if (url.username || url.password) return 'Remove credentials from the URL.';
	} catch {
		return 'Check the hostname and port.';
	}
}

export function validClientUrl(value: string): boolean {
	return !clientUrlError(value);
}

export function isEntraIssuer(issuer?: string) {
	if (!issuer) return false;
	try {
		return new URL(issuer).hostname === 'login.microsoftonline.com';
	} catch {
		return false;
	}
}

export const httpWarning =
	'HTTP leaves credentials exposed in transit. Some clients may require HTTPS.';

export function usesRemoteHttp(value: string): boolean {
	try {
		const url = new URL(value);
		return (
			url.protocol === 'http:' &&
			!['localhost', 'localhost.', '[::1]'].includes(url.hostname) &&
			!/^127\.\d+\.\d+\.\d+$/.test(url.hostname)
		);
	} catch {
		return false;
	}
}

export function shellQuote(value: string) {
	return `'${value.replaceAll("'", "'\\''")}'`;
}

/** Scopes beyond the standard OpenID Connect ones, such as an Entra API scope. */
export function apiScopes(scopes: string[]) {
	return scopes.filter(scope => !['openid', 'profile', 'email', 'offline_access'].includes(scope));
}
