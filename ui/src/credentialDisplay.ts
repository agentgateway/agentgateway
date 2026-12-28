import type {
	ConfigResource,
	LlmSettingsResource,
	McpSettingsResource
} from '@/api/configResourcesApi';
import { trafficGatewayMap } from '@/traffic';
import type { VirtualApiKey } from '@/types';

export function gatewayTargets(rows: ConfigResource<'traffic.gateway'>[] = []) {
	return Object.fromEntries(
		Object.entries(trafficGatewayMap(rows)).flatMap(([name, gateway]) => {
			const listeners = gateway.listeners?.length ? gateway.listeners : [gateway];
			return listeners.flatMap((listener, i) => {
				if (listener.protocol === 'TCP' || listener.protocol === 'TLS') return [];
				const index = listener === gateway ? -1 : i;
				const ref = index < 0 ? name : `${name}/${gateway.listeners?.[i].name ?? `listener${i}`}`;
				return [[ref, { name, gateway, index, listener }] as const];
			});
		})
	);
}

type Targets = ReturnType<typeof gatewayTargets>;
export type HttpListener = Targets[string]['listener'];
export type FeatureSettings = LlmSettingsResource | McpSettingsResource;

export function featureListenerRefs(settings: FeatureSettings, targets: Targets) {
	const refs =
		typeof settings.gateways === 'string' ? [settings.gateways] : (settings.gateways ?? []);
	if (!refs.length) {
		if (settings.port != null || ('tls' in settings && settings.tls)) return [];
		return Object.keys(targets).filter(ref => targets[ref].name === 'default');
	}
	// Retain unresolved references so a missing listener cannot silently narrow a feature's scope.
	const resolved = new Set<string>();
	for (const ref of refs) {
		const matches = Object.keys(targets).filter(key => key === ref || targets[key].name === ref);
		if (!matches.length) resolved.add(ref);
		for (const key of matches) resolved.add(key);
	}
	return [...resolved];
}

export function apiKeyRef(row: { kind: string; id: string }) {
	return `${row.kind}:${row.id}`;
}

export function featureGatewayListeners(
	settings: FeatureSettings,
	gateways: ConfigResource<'traffic.gateway'>[]
) {
	const targets = gatewayTargets(gateways);
	return featureListenerRefs(settings, targets).map(ref => targets[ref]?.listener);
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

export function requiresMoreThanApiKey(listener: HttpListener | undefined) {
	return (
		!listener ||
		blocksAnonymous('oidc', listener.oidc) ||
		blocksAnonymous('basicAuth', listener.basicAuth) ||
		blocksAnonymous('jwtAuth', listener.jwtAuth)
	);
}
