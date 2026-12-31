import { Link } from '@tanstack/react-router';
import { Button } from 'antd';
import { CircleAlert, CircleCheck, CircleX } from 'lucide-react';

import { type ConfigResource, settingsBySource } from '@/api/configResourcesApi';
import { apiScopes, isEntraIssuer } from '@/clientSetup';
import { featureListenerRefs, gatewayTargets } from '@/credentialDisplay';
import type { LocalJwtConfig, LocalOidcConfig } from '@/gateway-config';
import {
	useConfigResourcesByKind,
	useUpsertConfigResource,
	useUpsertPolicyResource
} from '@/hooks';

/** A resource that fixes write to; fixes sharing a target are saved together. */
type FixTarget = {
	key: string;
	initial: unknown;
	commit: (value: unknown) => Promise<unknown>;
};

/** A policy change that makes the gateway accept the client's tokens. */
export type SignInFix = {
	id: string;
	label: string;
	original: unknown;
	modified: unknown;
	target: FixTarget;
	apply: (value: unknown) => unknown;
};

/** Saves fixes with one write per resource. */
export async function saveSignInFixes(fixes: SignInFix[]) {
	for (const key of new Set(fixes.map(fix => fix.target.key))) {
		const group = fixes.filter(fix => fix.target.key === key);
		const { initial, commit } = group[0].target;
		await commit(group.reduce((value, fix) => fix.apply(value), initial));
	}
}

export type SignInCheckItem = {
	state: 'ok' | 'warn' | 'bad';
	text: string;
	fix?: SignInFix;
	link?: { to: string; hash?: string; label: string };
};

type Source = {
	label: string;
	oidc?: LocalOidcConfig | null;
	jwtAuth?: LocalJwtConfig | null;
	fileOwned: boolean;
	target: FixTarget;
	apply: (value: unknown, oidc: LocalOidcConfig) => unknown;
};

/**
 * Whether the LLM gateway accepts tokens that a native client signing in as `clientId` at `issuer`
 * receives, with fixes for the policies that reject or ignore them. `inferredIssuer` is the only
 * issuer the LLM gateway's SSO and JWT policies trust, if there is exactly one.
 */
export function useClientSignInCheck(props: {
	clientId: string;
	issuer: string;
	scopes: string[];
}) {
	const policyQuery = useConfigResourcesByKind('llm.policy');
	const settingsQuery = useConfigResourcesByKind('llm.settings');
	const gatewayQuery = useConfigResourcesByKind('traffic.gateway');
	const upsertGateway = useUpsertConfigResource();
	const upsertPolicy = useUpsertPolicyResource();
	const clientId = props.clientId.trim();
	if (!policyQuery.isSuccess || !settingsQuery.isSuccess || !gatewayQuery.isSuccess)
		return { items: [], ready: false, inferredIssuer: '' };

	const policyRows = policyQuery.data.resources;
	const policy = (id: string) => policyRows.find(row => row.id === id);
	const targets = gatewayTargets(gatewayQuery.data.resources);
	const refs = featureListenerRefs(
		settingsBySource(settingsQuery.data.resources).merged,
		targets
	).filter(ref => targets[ref]);
	const sources: Source[] = [
		{
			label: 'the LLM settings',
			oidc: policy('oidc')?.value as LocalOidcConfig | undefined,
			jwtAuth: policy('jwtAuth')?.value as LocalJwtConfig | undefined,
			fileOwned: policy('oidc')?.source === 'file',
			target: {
				key: 'llm.policy:oidc',
				initial: undefined,
				commit: value =>
					upsertPolicy.mutateAsync({
						kind: 'llm.policy',
						id: 'oidc',
						value: value as LocalOidcConfig,
						row: policy('oidc')
					})
			},
			apply: (_, oidc) => oidc
		},
		...refs.map((ref): Source => {
			const { name, gateway, index, listener } = targets[ref];
			const row = gatewayQuery.data.resources.find(item => item.id === name);
			return {
				label: `gateway ${ref}`,
				oidc: listener.oidc,
				jwtAuth: listener.jwtAuth,
				fileOwned: row?.source === 'file',
				target: {
					key: `traffic.gateway:${name}`,
					initial: gateway,
					commit: value =>
						upsertGateway.mutateAsync({
							kind: 'traffic.gateway',
							value: {
								name,
								...Object.fromEntries(
									Object.entries(value as typeof gateway).filter(([, v]) => v != null)
								)
							} as ConfigResource<'traffic.gateway'>['value'],
							previousId: name,
							row
						})
				},
				apply: (value, oidc) => {
					const current = value as typeof gateway;
					return index < 0
						? { ...current, oidc }
						: {
								...current,
								listeners: current.listeners?.map((item, i) =>
									i === index ? { ...item, oidc } : item
								)
							};
				}
			};
		})
	];

	const policyIssuers = [
		...new Set(
			sources.flatMap(({ oidc, jwtAuth }) => [
				...(oidc ? [oidc.issuer] : []),
				...(jwtAuth ? ('providers' in jwtAuth ? jwtAuth.providers : [jwtAuth]) : []).map(
					provider => provider.issuer
				)
			])
		)
	];
	const inferredIssuer = policyIssuers.length === 1 ? policyIssuers[0] : '';
	if (!clientId) return { items: [], ready: false, inferredIssuer };

	const items: SignInCheckItem[] = [];
	const issuer = (props.issuer.trim() || inferredIssuer).replace(/\/+$/, '');
	const sameIssuer = (value?: string | null) => value?.trim().replace(/\/+$/, '') === issuer;
	const entra = isEntraIssuer(issuer);
	const apiScopeList = apiScopes(props.scopes);
	// Entra access tokens carry the API app's ID, which `api://<app id>/scope` names.
	const audience = entra
		? apiScopeList.map(scope => /^api:\/\/([0-9a-f-]{36})\//i.exec(scope)?.[1]).find(Boolean)
		: clientId;
	if (entra && !apiScopeList.length) {
		items.push({
			state: 'bad',
			text: 'Microsoft Entra needs an API scope, as described in step 1. Add it under Advanced sign-in settings.'
		});
	} else if (entra && !audience) {
		items.push({
			state: 'warn',
			text: "Sign-ins carry the API app's application (client) ID. Make sure SSO trusts it, or use the api://<application ID>/ form of the scope so this check can tell."
		});
	}
	if (!issuer) {
		items.push({
			state: 'bad',
			text: 'Enter your identity provider URL above, or set up SSO for LLM access first.',
			link: { to: '/access/authentication', label: 'Set up SSO' }
		});
		return { items, ready: false, inferredIssuer };
	}

	const fix = (source: Source, label: string, oidc: LocalOidcConfig): SignInFix | undefined =>
		source.fileOwned
			? undefined
			: {
					id: `${source.label}:oidc`,
					label,
					original: { [source.label]: { oidc: source.oidc } },
					modified: { [source.label]: { oidc } },
					target: source.target,
					apply: value => source.apply(value, oidc)
				};
	const fileNote = (source: Source) =>
		source.fileOwned ? ' Edit the configuration file to change it.' : '';

	let matched = false;
	const validated = new Set<'oidc' | 'jwtAuth'>();
	let enforced = false;
	for (const source of sources) {
		const oidc = source.oidc;
		if (oidc && sameIssuer(oidc.issuer)) {
			matched = true;
			const credentials = oidc.credentials ?? 'session';
			const accepted = oidc.bearer?.audiences ?? [oidc.clientId];
			const untrusted = audience && !accepted.includes(audience) ? audience : undefined;
			if (credentials === 'session') {
				items.push({
					state: 'bad',
					text: `SSO on ${source.label} only allows browser logins, so apps signing in as ${clientId} are turned away.${fileNote(source)}`,
					fix: fix(source, 'Allow app sign-ins', {
						...oidc,
						credentials: 'sessionOrBearer',
						...(untrusted ? { bearer: { audiences: [untrusted, ...accepted] } } : {})
					})
				});
				continue;
			}
			if (untrusted) {
				const addAudience = fix(source, `Trust ${untrusted}`, {
					...oidc,
					bearer: { audiences: [untrusted, ...accepted] }
				});
				items.push(
					oidc.bearer
						? {
								state: 'warn',
								text: `SSO on ${source.label} only accepts sign-ins meant for ${accepted.join(', ')}. Trust ${audience} too, unless your identity provider already issues tokens for one of those.${fileNote(source)}`,
								fix: addAudience
							}
						: {
								state: 'bad',
								text: `SSO on ${source.label} doesn't trust sign-ins from ${audience} yet, so they are ${credentials === 'sessionOrBearer' ? 'turned away' : 'treated as anonymous'}.${fileNote(source)}`,
								fix: addAudience
							}
				);
				continue;
			}
			validated.add('oidc');
			enforced ||= credentials === 'sessionOrBearer';
			items.push({
				state: 'ok',
				text: `SSO on ${source.label} accepts sign-ins from this app.`
			});
		}
	}
	for (const source of sources) {
		const jwt = source.jwtAuth;
		const providers = jwt ? ('providers' in jwt ? jwt.providers : [jwt]) : [];
		const provider = providers.find(item => sameIssuer(item.issuer));
		if (jwt && provider) {
			matched = true;
			const accepted = provider.audiences ?? [];
			if (audience && accepted.length && !accepted.includes(audience)) {
				items.push({
					state: 'warn',
					text: `Token validation on ${source.label} only accepts sign-ins meant for ${accepted.join(', ')}. Add ${audience} to its audiences, unless your identity provider already issues tokens for one of those.`
				});
				continue;
			}
			validated.add('jwtAuth');
			enforced ||= jwt.mode === 'strict';
			items.push({
				state: 'ok',
				text: `Token validation on ${source.label} accepts sign-ins from this app.`
			});
		}
	}
	if (!matched) {
		items.push({
			state: 'bad',
			text: `Nothing on the LLM gateway checks sign-ins from ${issuer}. Set up SSO for LLM access first.`,
			link: { to: '/access/authentication', label: 'Set up SSO' }
		});
	}

	const required = policy('requireAuthentication')?.value;
	if (validated.size && Array.isArray(required) && required.length) {
		if (!required.some(kind => validated.has(kind as 'oidc' | 'jwtAuth')))
			items.push({
				state: 'bad',
				text: `LLM access only allows ${required.join(' or ')}, so signed-in apps are turned away.`,
				link: { to: '/access/authentication', label: 'Allow SSO' }
			});
	} else if (validated.size && !enforced) {
		items.push({
			state: 'warn',
			text: 'Sign-in works, but is not required: anyone who can reach the gateway can use it without signing in.',
			link: { to: '/access/authentication', label: 'Require sign-in' }
		});
	}
	return { items, ready: !items.some(item => item.state === 'bad'), inferredIssuer };
}

const icons = { ok: CircleCheck, warn: CircleAlert, bad: CircleX };

export function SignInChecklist(props: {
	items: SignInCheckItem[];
	staged: string[];
	onToggle: (id: string) => void;
}) {
	return (
		<ul className="sign-in-check">
			{props.items.map(item => {
				const Icon = icons[item.state];
				const fixId = item.fix?.id;
				return (
					<li key={item.text} className={item.state}>
						<Icon size={16} />
						<span>{item.text}</span>
						{item.fix &&
							(props.staged.includes(item.fix.id) ? (
								<Button size="small" type="link" onClick={() => fixId && props.onToggle(fixId)}>
									Staged, undo
								</Button>
							) : (
								<Button size="small" onClick={() => fixId && props.onToggle(fixId)}>
									{item.fix.label}
								</Button>
							))}
						{item.link && (
							<Link to={item.link.to} hash={item.link.hash}>
								{item.link.label}
							</Link>
						)}
					</li>
				);
			})}
		</ul>
	);
}
