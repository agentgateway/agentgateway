import { useQuery } from '@tanstack/react-query';
import { AutoComplete, Button, Input } from 'antd';
import { Pencil, SlidersHorizontal } from 'lucide-react';
import { useState } from 'react';

import { type CatalogModel, getModelCatalog } from '@/api/costsApi';
import { catalogProviderKeys } from '@/components/CatalogModelSelector';
import { ProviderIcon } from '@/components/ProviderIcon';
import { providerDisplayName } from '@/config';
import { isWildcardModelName, wildcardMatchesModel } from '@/modelResolution';

export type RoutingUpstream =
	| { kind: 'same' }
	| { kind: 'strip'; prefix: string }
	| { kind: 'fixed'; model: string }
	| { kind: 'expression' };

type ChatModel = { id: string; released: number };

// The model family each provider is best known for. Aggregators host many vendors' models, and
// an example from the provider's own family reads as the obvious one.
const PROVIDER_FAMILIES: Record<string, string> = {
	openai: 'gpt-',
	azure: 'gpt-',
	copilot: 'gpt-',
	anthropic: 'claude-',
	gemini: 'gemini-',
	vertex: 'gemini-',
	bedrock: 'anthropic.claude-',
	xai: 'grok-',
	mistral: 'mistral-',
	cohere: 'command-'
};

const RECENT_MS = 90 * 24 * 60 * 60 * 1000;

/** The routing diagram and the chat test use the same client request. */
export function useModelRoutingPreview(props: {
	match: string;
	upstream: RoutingUpstream;
	provider: string | null;
	bedrockRegion?: string | null;
	/** Model names already configured for this provider, preferred as examples. */
	configuredModels: string[];
	onCustomize?: () => void;
}) {
	const match = props.match.trim();
	const wildcard = isWildcardModelName(match);
	const catalog = useQuery({
		enabled: Boolean(match && props.provider),
		queryKey: ['model-catalog'],
		queryFn: getModelCatalog,
		staleTime: Number.POSITIVE_INFINITY,
		retry: false
	});
	const [typed, setTyped] = useState<{ match: string; name: string }>();
	const keys = catalogProviderKeys(props.provider);
	const providers = Object.entries(catalog.data?.providers ?? {}).filter(([provider]) =>
		keys.includes(provider.toLowerCase())
	);
	const chatModels = wildcard
		? providers.flatMap(([, provider]) =>
				Object.entries(provider.models)
					.filter(([, model]) => isGeneralChat(model))
					.map(([id, model]) => ({ id, released: Date.parse(model.released ?? '') || 0 }))
			)
		: [];
	const clientName = (id: string) => {
		const candidates =
			props.upstream.kind === 'strip'
				? [`${props.upstream.prefix}${id}`]
				: [id, match.replace('*', id)];
		return candidates.find(name => wildcardMatchesModel(match, name));
	};
	const example = wildcard
		? ((typed?.match === match ? typed.name : undefined) ??
			exampleModel(
				props.configuredModels,
				chatModels,
				props.provider,
				clientName,
				props.bedrockRegion
			) ??
			match.replace('*', 'model'))
		: match;
	const matched = !wildcard || wildcardMatchesModel(match, example);
	const upstreamModel = matched ? forwardedModel(props.upstream, example.trim()) : null;
	const catalogModel = upstreamModel
		? providers.map(([, provider]) => provider.models[upstreamModel]).find(Boolean)
		: undefined;
	return {
		...props,
		matched,
		upstreamModel,
		supportsChat:
			!catalog.isLoading && (catalogModel?.endpoints?.includes('/chat/completions') ?? true),
		disableReasoning: catalogModel?.reasoning?.effort?.includes('none') ?? false,
		match,
		wildcard,
		example,
		options: [...new Set(chatModels.flatMap(model => clientName(model.id) ?? []))]
			.sort()
			.map(value => ({ value })),
		onChange: (name: string) => setTyped({ match, name })
	};
}

export function ModelRoutingPreview(props: ReturnType<typeof useModelRoutingPreview>) {
	const { match, wildcard, example, matched, upstreamModel } = props;
	if (!match) return null;
	const providerName = props.provider ? providerDisplayName(props.provider) : 'the provider';
	const customize = props.onCustomize ? (
		<Button
			type="link"
			size="small"
			icon={<SlidersHorizontal size={13} />}
			onClick={props.onCustomize}
		>
			Customize
		</Button>
	) : null;

	if (!wildcard && upstreamModel === match) {
		return (
			<div className="route-preview route-preview-compact">
				<span className="route-caption">
					{props.provider ? <ProviderIcon provider={props.provider} /> : null}
					<span>
						Clients request <code>{match}</code> and {providerName} receives it unchanged.
					</span>
				</span>
				{customize}
			</div>
		);
	}

	return (
		<div className="route-preview">
			<div className="route-preview-header">
				<span>Example request</span>
				{customize}
			</div>
			<div className={matched ? 'route-preview-flow' : 'route-preview-flow route-preview-miss'}>
				{wildcard ? (
					<AutoComplete
						className="route-pill-editor"
						value={example}
						options={props.options}
						filterOption={(input, option) =>
							String(option?.value ?? '')
								.toLowerCase()
								.includes(input.toLowerCase())
						}
						popupMatchSelectWidth={false}
						onChange={props.onChange}
					>
						<Input
							aria-label="Example requested model"
							title="Try another model name"
							className="route-pill route-pill-input"
							style={{ width: `calc(${Math.max(example.length, 6)}ch + 56px)` }}
							suffix={<Pencil size={12} aria-hidden />}
						/>
					</AutoComplete>
				) : (
					<code className="route-pill">{example}</code>
				)}
				<span />
				<span className="route-node">
					<code className="route-pill route-pill-rule">{match}</code>
				</span>
				<span />
				<span className="route-node">
					{upstreamModel ? (
						<code className="route-pill" title={upstreamModel}>
							{upstreamModel}
						</code>
					) : (
						<span className="route-pill route-pill-empty">
							{matched ? upstreamPlaceholder(props.upstream) : 'No match'}
						</span>
					)}
				</span>
				<span className="route-caption">Client sends</span>
				<span />
				<span className="route-caption">{gatewayCaption(props.upstream, matched)}</span>
				<span />
				<span className="route-caption">
					{props.provider ? <ProviderIcon provider={props.provider} /> : null}
					{props.provider ? providerName : 'Provider'} receives
				</span>
			</div>
		</div>
	);
}

function isGeneralChat(model: CatalogModel) {
	return (
		!model.status &&
		!model.endpoints &&
		!model.tags?.includes('runtime') &&
		model.capabilities?.toolCall === true &&
		Boolean(model.modalities?.input?.includes('text')) &&
		Boolean(model.modalities?.output?.includes('text'))
	);
}

function forwardedModel(upstream: RoutingUpstream, example: string) {
	switch (upstream.kind) {
		case 'same':
			return example;
		case 'strip':
			return example.startsWith(upstream.prefix) ? example.slice(upstream.prefix.length) : example;
		case 'fixed':
			return upstream.model.trim() || null;
		case 'expression':
			return null;
	}
}

function upstreamPlaceholder(upstream: RoutingUpstream) {
	return upstream.kind === 'expression' ? 'Expression result' : 'Not set';
}

function gatewayCaption(upstream: RoutingUpstream, matched: boolean) {
	if (!matched) return 'Does not match';
	switch (upstream.kind) {
		case 'same':
			return 'Matches, forwards as-is';
		case 'strip':
			return (
				<>
					Matches, strips <code>{upstream.prefix}</code>
				</>
			);
		case 'fixed':
			return 'Matches, sends a fixed model';
		case 'expression':
			return 'Matches, rewrites with CEL';
	}
}

// Prefer lightweight chat tiers for example requests and connection tests.
function modelTier(id: string) {
	if (/(?:^|[./])claude-/.test(id)) {
		if (/-haiku\b/.test(id)) return 0;
		if (/-sonnet\b/.test(id)) return 1;
		if (/-opus\b/.test(id)) return 2;
		if (/-fable\b/.test(id)) return 3;
	}
	if (/(?:^|[./])gpt-/.test(id)) {
		if (/-(luna|nano)$/.test(id)) return 0;
		if (/-(terra|mini)$/.test(id)) return 1;
		if (/(?:-sol|gpt-\d+(?:\.\d+)?o?)$/.test(id)) return 2;
		if (/-(astra|pro)$/.test(id)) return 3;
	}
	return 4;
}

function exampleModel(
	configured: string[],
	chatModels: ChatModel[],
	provider: string | null,
	clientName: (id: string) => string | undefined,
	bedrockRegion?: string | null
) {
	const candidates = chatModels.filter(model => clientName(model.id));
	const known = candidates.find(model => configured.includes(model.id));
	if (known) return clientName(known.id);
	const family = PROVIDER_FAMILIES[(provider ?? '').toLowerCase()];
	const familyModels = family ? candidates.filter(model => model.id.startsWith(family)) : [];
	let pool = familyModels.length ? familyModels : candidates;
	if (bedrockRegion && family) {
		const geo = bedrockProfileGeo(bedrockRegion);
		const regional = candidates.filter(model => model.id.startsWith(`${geo}.${family}`));
		if (regional.length) pool = regional;
	}
	const newest = Math.max(0, ...pool.map(model => model.released));
	const best = pool
		.filter(model => model.released >= newest - RECENT_MS)
		.sort(
			(a, b) =>
				modelTier(a.id) - modelTier(b.id) || a.id.length - b.id.length || a.id.localeCompare(b.id)
		)[0];
	return best ? clientName(best.id) : undefined;
}

// Bedrock profile IDs use a geography rather than the full AWS region name.
function bedrockProfileGeo(region: string) {
	switch (region) {
		case 'ap-southeast-2':
		case 'ap-southeast-4':
			return 'au';
		case 'ap-northeast-1':
		case 'ap-northeast-3':
			return 'jp';
		case 'ap-south-1':
		case 'ap-south-2':
			return 'in';
		default:
			return region.startsWith('ap-') ? 'apac' : region.split('-')[0];
	}
}
