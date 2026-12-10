import { dump, load } from 'js-yaml';

import { tr } from '@/i18n';
import type { LocalRateLimitConfig, SchemaNode } from '@/policies/types';
import type { CorsPolicy, LlmPolicy } from '@/types';

export function policyEnabled(
	policies: (LlmPolicy | Record<string, unknown>) | null | undefined,
	key: string
) {
	const value = (policies as Record<string, unknown> | null | undefined)?.[key];
	if (Array.isArray(value)) return value.length > 0;
	return value !== undefined && value !== null;
}

export function policySummary(
	policies: (LlmPolicy | Record<string, unknown>) | null | undefined,
	key: string
) {
	const value = (policies as Record<string, unknown> | null | undefined)?.[key];
	if (!policyEnabled(policies, key)) return '';
	if (key === 'cors') {
		const cors = value as CorsPolicy;
		const origins = cors.allowOrigins ?? [];
		if (origins.includes('*')) return tr('policies.summary.corsAnyOrigin');
		if (origins.length === 0) return tr('policies.summary.corsNoOrigins');
		return origins.length === 1
			? origins[0].replace(/^https?:\/\//, '')
			: tr('policies.summary.corsOrigins', { count: origins.length });
	}
	if (key === 'jwtAuth') {
		const jwt = value as { mode?: string; issuer?: string };
		const mode = authModeLabel(jwt.mode);
		return jwt.issuer ? tr('policies.summary.jwtWithIssuer', { mode, issuer: jwt.issuer }) : mode;
	}
	if (key === 'oidc') {
		const oidc = value as { issuer?: string; clientId?: string };
		return (
			[oidc.clientId, oidc.issuer].filter(Boolean).join(', ') ||
			tr('policies.summary.oidcConfigured')
		);
	}
	if (key === 'apiKey') {
		const apiKey = value as { keys?: unknown[]; mode?: string };
		return tr('policies.summary.apiKeySummary', {
			count: apiKey.keys?.length ?? 0,
			mode: authModeLabel(apiKey.mode)
		});
	}
	if (key === 'localRateLimit') {
		const limits = value as LocalRateLimitConfig;
		if (!Array.isArray(limits)) return tr('policies.summary.conditionalLimits');
		const first = limits[0];
		if (!first) return tr('policies.summary.configured');
		const count = first.tokensPerFill ?? 1;
		return first.type === 'tokens'
			? tr('policies.summary.localRateLimitTokens', {
					count,
					interval: first.fillInterval,
					burst: first.maxTokens
				})
			: tr('policies.summary.localRateLimitRequests', {
					count,
					interval: first.fillInterval,
					burst: first.maxTokens
				});
	}
	if (key === 'authorization') {
		const authorization = value as {
			rules?: Array<unknown> | { allow?: unknown[]; deny?: unknown[]; require?: unknown[] };
		};
		const grouped =
			authorization.rules && !Array.isArray(authorization.rules) ? authorization.rules : {};
		const ordered = Array.isArray(authorization.rules) ? authorization.rules : [];
		const allow =
			(grouped.allow?.length ?? 0) +
			ordered.filter(
				rule =>
					typeof rule === 'string' || Boolean(rule && typeof rule === 'object' && 'allow' in rule)
			).length;
		const deny =
			(grouped.deny?.length ?? 0) +
			ordered.filter(rule => Boolean(rule && typeof rule === 'object' && 'deny' in rule)).length;
		const require =
			(grouped.require?.length ?? 0) +
			ordered.filter(rule => Boolean(rule && typeof rule === 'object' && 'require' in rule)).length;
		return tr('policies.summary.authorizationSummary', { allow, deny, require });
	}
	if (key === 'mcpAuthorization') {
		const rules = (value as { rules?: unknown[] }).rules ?? [];
		return tr('policies.summary.ruleCount', { count: rules.length });
	}
	if (key === 'backendAuth') {
		return backendAuthSummary(value);
	}
	return tr('policies.summary.configured');
}

export function schemaType(schema: SchemaNode | undefined) {
	if (!schema) return undefined;
	if (schema.const !== undefined) return typeof schema.const;
	if (schema.enum?.length) return typeof schema.enum[0];
	if (Array.isArray(schema.type)) return schema.type.find(type => type !== 'null');
	if (schema.type) return schema.type;
	if (schema.properties) return 'object';
	if (schema.items) return 'array';
	return undefined;
}

export function enumOptionDetails(
	schema: SchemaNode | undefined
): Array<{ value: string; label: string; description?: string }> {
	if (!schema) return [];
	if (schema.enum)
		return schema.enum.map(value => ({
			value: String(value),
			label: String(value)
		}));
	const variants = schema.oneOf ?? schema.anyOf;
	if (variants?.length)
		return variants.flatMap(item => {
			if (item.const !== undefined) {
				return [
					{
						value: String(item.const),
						label: String(item.const),
						description: item.description
					}
				];
			}
			const properties = item.properties ? Object.keys(item.properties) : [];
			if (properties.length === 1) {
				return [
					{
						value: properties[0],
						label: properties[0],
						description: item.description
					}
				];
			}
			return [];
		});
	return [];
}

export function isRecord(value: unknown): value is Record<string, unknown> {
	return Boolean(value && typeof value === 'object' && !Array.isArray(value));
}

export function cleanEmpty(value: unknown): unknown {
	if (Array.isArray(value)) {
		const next = value.map(cleanEmpty).filter(item => item !== undefined);
		return next.length > 0 ? next : undefined;
	}
	if (!isRecord(value)) return value === '' || value === null ? undefined : value;
	const next: Record<string, unknown> = {};
	for (const [key, item] of Object.entries(value)) {
		const cleaned = cleanEmpty(item);
		if (cleaned !== undefined) next[key] = cleaned;
	}
	// Empty objects can enable features or select configuration variants.
	return next;
}

export function lines(values: string[] | undefined) {
	return values?.join('\n') ?? '';
}

export function toText(value: unknown) {
	return typeof value === 'string' ? value : JSON.stringify(value, null, 2);
}

export function toYamlText(value: unknown) {
	return dump(value, { noRefs: true, lineWidth: 100 });
}

export function toYamlMappingText(value: unknown) {
	if (!value || typeof value !== 'object' || Array.isArray(value)) return '';
	return Object.keys(value).length ? toYamlText(value) : '';
}

export function parseYamlText(value: string) {
	return load(value) as unknown;
}

export function appendUnique(values: string[], value: string) {
	return values.some(item => item.toLowerCase() === value.toLowerCase())
		? values
		: [...values, value];
}

export function toggleStringSet(values: Set<string>, value: string) {
	const next = new Set(values);
	if (next.has(value)) {
		next.delete(value);
	} else {
		next.add(value);
	}
	return next;
}

export function titleFromKey(key: string) {
	const title = key
		.replace(/([a-z0-9])([A-Z])/g, '$1 $2')
		.replace(/^./, first => first.toUpperCase());
	return title.replace(/\b(Api|Jwt|Oidc|Cors|Csrf|A2a|Ai|Mcp|Http|Tcp|Tls|Url)\b/g, word => {
		const acronyms: Record<string, string> = {
			A2a: 'A2A',
			Ai: 'AI',
			Api: 'API',
			Cors: 'CORS',
			Csrf: 'CSRF',
			Http: 'HTTP',
			Jwt: 'JWT',
			Mcp: 'MCP',
			Oidc: 'OIDC',
			Tcp: 'TCP',
			Tls: 'TLS',
			Url: 'URL'
		};
		return acronyms[word] ?? word;
	});
}

function authModeLabel(mode: string | undefined) {
	if (mode === 'strict') return tr('policies.summary.authModeStrict');
	if (mode === 'permissive') return tr('policies.summary.authModePermissive');
	if (!mode || mode === 'optional') return tr('policies.summary.authModeOptional');
	return mode;
}

function backendAuthSummary(value: unknown) {
	if (value === 'copilot') return 'GitHub Copilot';
	if (!isRecord(value)) return tr('policies.summary.configured');
	if ('oauth' in value) {
		const oauth = value.oauth;
		if (!isRecord(oauth)) return tr('policies.summary.backendAuthOAuth');
		const target =
			typeof oauth.host === 'string'
				? oauth.host
				: typeof oauth.backend === 'string'
					? oauth.backend
					: isRecord(oauth.service) && typeof oauth.service.name === 'string'
						? oauth.service.name
						: '';
		return target
			? tr('policies.summary.backendAuthOAuthTarget', { target })
			: tr('policies.summary.backendAuthOAuth');
	}
	if ('crossAppAccess' in value) return tr('policies.summary.backendAuthCrossAppAccess');
	if ('passthrough' in value) return tr('policies.summary.backendAuthPassthrough');
	if ('key' in value) return tr('policies.summary.backendAuthStaticKey');
	if ('gcp' in value) return 'Google Cloud';
	if ('aws' in value) return 'AWS';
	if ('azure' in value) return 'Azure';
	return tr('policies.summary.configured');
}
