import type { RuntimeEndpoint } from '@/api/runtimeApi';

type PlaygroundEndpoint = {
	baseUrl: string;
	sameOrigin: boolean;
};

type GatewayScheme = 'http' | 'https';

export function gatewayOrigin(port: number, scheme = currentWindowScheme()) {
	const hostname = bracketIpv6(window.location.hostname || 'localhost');
	const portSuffix = defaultPort(scheme) === port ? '' : `:${port}`;
	return `${scheme}://${hostname}${portSuffix}`;
}

export function gatewayEndpoint(port: number, path = '', scheme = currentWindowScheme()) {
	return `${gatewayOrigin(port, scheme)}${path}`;
}

export function llmPlaygroundEndpoint(endpoint: RuntimeEndpoint | undefined): PlaygroundEndpoint {
	return playgroundEndpoint(endpoint, '', 4000, currentWindowScheme());
}

export function mcpPlaygroundEndpoint(
	endpoint: RuntimeEndpoint | undefined,
	path = '/mcp'
): PlaygroundEndpoint {
	return playgroundEndpoint(endpoint, path, 3000, 'http');
}

export function llmGatewayOrigin(endpoint: RuntimeEndpoint | undefined) {
	const { baseUrl, sameOrigin } = llmPlaygroundEndpoint(endpoint);
	// When the UI is served from the same gateway, the browser's origin is the externally reachable
	// address, even behind a reverse proxy that changes the scheme or port.
	return sameOrigin ? `${window.location.origin}${baseUrl}` : baseUrl;
}

// The UI on the gateway it's attached to, or null when the config doesn't attach it to one.
export function uiGatewayUrl(endpoint: RuntimeEndpoint | undefined, basePath = '') {
	if (endpoint?.kind !== 'listener') return null;
	return `${gatewayOrigin(endpoint.port, endpoint.scheme)}${basePath}/ui/`;
}

export function mcpGatewayUrl(endpoint: RuntimeEndpoint | undefined, path = '/mcp') {
	const { baseUrl, sameOrigin } = mcpPlaygroundEndpoint(endpoint, path);
	return sameOrigin ? `${window.location.origin}${baseUrl}` : baseUrl;
}

export function isSameOriginUrl(url: string) {
	const trimmed = url.trim();
	if (!trimmed) return true;
	try {
		return new URL(trimmed, window.location.origin).origin === window.location.origin;
	} catch {
		return false;
	}
}

// The runtime resolves endpoints from the effective config. The defaults stand in until it has
// loaded, and for a surface the config does not set.
function playgroundEndpoint(
	endpoint: RuntimeEndpoint | undefined,
	path: string,
	defaultPort: number,
	defaultScheme: GatewayScheme
): PlaygroundEndpoint {
	if (endpoint?.kind === 'sameOrigin') {
		return { baseUrl: `${endpoint.basePath}${path}`, sameOrigin: true };
	}
	return {
		baseUrl: gatewayEndpoint(
			endpoint?.port ?? defaultPort,
			path,
			endpoint?.scheme ?? defaultScheme
		),
		sameOrigin: false
	};
}

function bracketIpv6(hostname: string) {
	return hostname.includes(':') && !hostname.startsWith('[') ? `[${hostname}]` : hostname;
}

function currentWindowScheme(): GatewayScheme {
	return window.location.protocol === 'https:' ? 'https' : 'http';
}

function defaultPort(scheme: GatewayScheme) {
	return scheme === 'https' ? 443 : 80;
}
