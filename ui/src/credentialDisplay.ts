import type {
	ConfigResource,
	LlmSettingsResource,
	McpSettingsResource
} from '@/api/configResourcesApi';
import type { TrafficGateway, VirtualApiKey } from '@/types';

export function httpListeners(gateway: TrafficGateway | undefined, listener?: string) {
	if (!gateway) return [];
	const listeners = gateway.listeners?.length ? gateway.listeners : [gateway];
	return listeners.filter(
		(item, index) =>
			item.protocol !== 'TCP' &&
			item.protocol !== 'TLS' &&
			(!listener || listener === (gateway.listeners?.[index]?.name ?? `listener${index}`))
	);
}

export function apiKeyRef(row: { kind: string; id: string }) {
	return `${row.kind}:${row.id}`;
}

export function featureGatewayListeners(
	settings: LlmSettingsResource | McpSettingsResource,
	gateways: ConfigResource<'traffic.gateway'>[]
) {
	let refs =
		typeof settings.gateways === 'string' ? [settings.gateways] : (settings.gateways ?? []);
	if (!refs.length) {
		if (settings.port != null || ('tls' in settings && settings.tls)) return [];
		refs = ['default'];
	}
	// Keep unresolved references so callers can check whether every listener accepts a method.
	return refs.flatMap(ref => {
		const [name, listener] = ref.split('/');
		const gateway = gateways.find(row => row.id === name)?.value;
		const matching = httpListeners(gateway, listener);
		return matching.length ? matching : [undefined];
	});
}

export const keyHintMetadata = 'agentgateway.dev/keyHint';

export function maskKey(key: string) {
	if (key.length <= 10) return key;
	return `${key.slice(0, 7)}...${key.slice(-4)}`;
}

export function hasKeyValue<T extends { metadata?: unknown }>(key: T): key is T & { key: string } {
	return typeof (key as { key?: unknown }).key === 'string';
}

export function keyDisplay(key: VirtualApiKey) {
	if (hasKeyValue(key)) return maskKey(key.key);
	const hint = metadataRecord(key.metadata)[keyHintMetadata];
	return typeof hint === 'string' && hint ? hint : '****';
}

export function keyLabel(key: VirtualApiKey) {
	const metadata = metadataRecord(key.metadata);
	const name =
		typeof metadata.name === 'string' && metadata.name.trim() ? metadata.name.trim() : '';
	return name ? `${name} (${keyDisplay(key)})` : keyDisplay(key);
}

function metadataRecord(value: unknown): Record<string, unknown> {
	return value && typeof value === 'object' && !Array.isArray(value)
		? (value as Record<string, unknown>)
		: {};
}

export function blocksAnonymous(key: string, value: unknown) {
	if (!value || typeof value !== 'object') return false;
	const policy = value as { mode?: string; credentials?: string };
	if (key === 'oidc')
		return policy.credentials !== 'passive' && policy.credentials !== 'permissive';
	if (key === 'mcpAuthentication') return (policy.mode ?? 'strict') === 'strict';
	return policy.mode === 'strict';
}
