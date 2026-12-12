import type { ConfigResource, LlmSettingsResource } from '@/api/configResourcesApi';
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

// The browser can reach any of the attached HTTP listeners. Only default to a
// global key when all of them accept it, or LLM has its own API key policy.
export function llmGatewayAcceptsApiKeys(
	llm: LlmSettingsResource,
	gateways: ConfigResource<'traffic.gateway'>[]
) {
	let refs = typeof llm.gateways === 'string' ? [llm.gateways] : (llm.gateways ?? []);
	if (!refs.length) {
		if (llm.port != null || llm.tls) return false;
		refs = ['default'];
	}
	return refs.every(ref => {
		const [name, listener] = ref.split('/');
		const gateway = gateways.find(row => row.id === name)?.value;
		const matching = httpListeners(gateway, listener);
		return matching.length > 0 && matching.every(item => item.apiKey);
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
