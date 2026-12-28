import type { RuntimeInfo } from '@/api/runtimeApi';

type GatewayScheme = 'http' | 'https';

export function gatewayOrigin(port: number, scheme = currentWindowScheme()) {
	const hostname = bracketIpv6(window.location.hostname || 'localhost');
	const portSuffix = defaultPort(scheme) === port ? '' : `:${port}`;
	return `${scheme}://${hostname}${portSuffix}`;
}

// Setup URLs are public gateway roots, including any external path prefix.
export function llmGatewayOrigin(runtime: RuntimeInfo | undefined) {
	return gatewayBaseUrl(runtime, 'llm');
}

export function mcpGatewayUrl(runtime: RuntimeInfo | undefined, path = '/mcp') {
	return gatewayBaseUrl(runtime, 'mcp') + path;
}

function gatewayBaseUrl(runtime: RuntimeInfo | undefined, surface: 'llm' | 'mcp') {
	const configured = runtime?.ui.clientSetup?.[surface]?.baseUrl;
	if (configured) return configured.replace(/\/+$/, '');
	const endpoint = runtime?.config?.endpoints[surface];
	if (endpoint?.kind === 'sameOrigin') return window.location.origin + endpoint.basePath;
	if (endpoint) return gatewayOrigin(endpoint.port, endpoint.scheme);
	return surface === 'llm' ? gatewayOrigin(4000) : gatewayOrigin(3000, 'http');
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

function bracketIpv6(hostname: string) {
	return hostname.includes(':') && !hostname.startsWith('[') ? `[${hostname}]` : hostname;
}

function currentWindowScheme(): GatewayScheme {
	return window.location.protocol === 'https:' ? 'https' : 'http';
}

function defaultPort(scheme: GatewayScheme) {
	return scheme === 'https' ? 443 : 80;
}
