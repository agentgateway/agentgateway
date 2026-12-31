import { Link } from '@tanstack/react-router';
import { Button, Collapse } from 'antd';
import { Shield, TriangleAlert } from 'lucide-react';
import type { ComponentProps, ReactNode } from 'react';
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';

import { type PolicyResourceKind, settingsBySource } from '@/api/configResourcesApi';
import { authPolicyWarning } from '@/authPolicies';
import { Dropdown, PageHeader, StatusBanner, Tooltip, YamlBlock } from '@/components/Primitives';
import { ensureLlm, ensureMcpPolicies } from '@/config';
import { blocksAnonymous, featureListenerRefs, gatewayTargets } from '@/credentialDisplay';
import { useStickyQueryParam } from '@/drawerRouteState';
import {
	resetFinishedSaves,
	useConfigResourcesByKind,
	useDeleteConfigResource,
	useLoadedRow,
	useRawGatewayConfig,
	useRuntimeInfo,
	useUpsertPolicyResource
} from '@/hooks';
import { mcpResourceId, splitMcpResourceId } from '@/mcp';
import { PolicyDrawer } from '@/policies/PolicyDrawer';
import { PolicyRowContent } from '@/policies/PolicyRow';
import { policyEnabled, policySummary, titleFromKey } from '@/policies/policyUtils';
import { policyUi } from '@/policies/registry';
import type { PolicyKey } from '@/policies/types';
import { useSchemaHelp } from '@/schemaHelp';
import type { GatewayConfig } from '@/types';

const trafficShaping = {
	title: 'Traffic Shaping',
	keys: ['localRateLimit', 'remoteRateLimit', 'concurrencyLimit', 'retry', 'timeout'] as PolicyKey[]
};
const llmPolicySections: Array<{ title: string; keys: PolicyKey[] }> = [
	{
		title: 'Access',
		keys: [
			'requireAuthentication',
			'cors',
			'apiKey',
			'basicAuth',
			'jwtAuth',
			'oidc',
			'authorization',
			'extAuthz'
		] as PolicyKey[]
	},
	{ title: 'Safety', keys: ['guardrails'] as PolicyKey[] },
	trafficShaping,
	{ title: 'Mutation', keys: ['transformations', 'extProc'] as PolicyKey[] }
];

export function PoliciesPage() {
	return (
		<PolicyCatalogPage
			title="LLM Policies"
			description="Configure top-level behavior that applies before model-specific routing."
			schemaRoot="LocalLLMPolicy"
			resourceKind="llm.policy"
			sections={llmPolicySections}
			yamlDescription="Read-only view of LLM policies, including database-backed resources in hybrid mode."
			managedLinks={{
				guardrails: { to: '/llm/guardrails', summary: 'Managed on Guardrails' }
			}}
			onSavePolicy={(next, key, value) => {
				const llm = ensureLlm(next);
				if (key === 'apiKey' && value && llm.policies?.apiKey?.keys)
					value = { ...(value as object), keys: llm.policies.apiKey.keys };
				llm.policies ??= {};
				(llm.policies as Record<string, unknown>)[key] = value;
			}}
		/>
	);
}

const mcpPolicySections: Array<{ title: string; keys: PolicyKey[] }> = [
	{
		title: 'MCP',
		keys: ['mcpAuthentication', 'mcpAuthorization', 'mcpGuardrails'] as PolicyKey[]
	},
	{
		title: 'Access',
		keys: ['requireAuthentication', 'authorization', 'cors', 'extAuthz', 'jwtAuth'] as PolicyKey[]
	},
	trafficShaping,
	{ title: 'Mutation', keys: ['transformations', 'extProc'] as PolicyKey[] }
];

export function McpPoliciesPage() {
	const targetQuery = useConfigResourcesByKind('mcp.target');
	const policyQuery = useConfigResourcesByKind('mcp.policy');
	const settingsQuery = useConfigResourcesByKind('mcp.settings');
	const endpoints = useMemo(() => {
		const targets = targetQuery.data?.resources ?? [];
		const paths = new Set([
			...targets.map(resource => resource.value.endpoint),
			...(policyQuery.data?.resources ?? []).map(
				resource => splitMcpResourceId(resource.id).endpoint
			),
			...(settingsQuery.data?.resources ?? []).map(resource => resource.value.endpoint)
		]);
		paths.delete(undefined);
		// The top-level targets are the targets of the /mcp endpoint.
		if (paths.size > 0 && targets.some(resource => !resource.value.endpoint)) paths.add('/mcp');
		return ([...paths] as string[]).sort((a, b) => Number(b === '/mcp') - Number(a === '/mcp'));
	}, [targetQuery.data, policyQuery.data, settingsQuery.data]);
	const [endpointParam, setEndpointParam] = useStickyQueryParam('endpoint');
	const endpoint = endpoints.find(item => item === endpointParam);
	return (
		<PolicyCatalogPage
			key={endpoint ?? ''}
			title="MCP Policies"
			description={
				endpoint
					? `Policies for ${endpoint}. They replace shared policies; authorization rules add to them.`
					: endpoints.length
						? 'Policies shared by all MCP endpoints.'
						: 'Configure top-level behavior for MCP gateway traffic.'
			}
			actions={
				endpoints.length ? (
					<div className="policy-scope">
						<span>Applies to</span>
						<Dropdown
							ariaLabel="Applies to"
							value={endpoint ?? ''}
							searchable={endpoints.length > 8}
							options={[
								{ value: '', label: 'All endpoints' },
								...endpoints.map(item => ({ value: item, label: item }))
							]}
							onChange={value => setEndpointParam(value || null)}
						/>
					</div>
				) : undefined
			}
			schemaRoot="FilterOrPolicy"
			resourceKind="mcp.policy"
			resourceId={key => mcpResourceId(key, endpoint)}
			policyNote={key => {
				// Authorization rules from both scopes apply; other policies replace the shared one.
				const combines = key === 'authorization' || key === 'mcpAuthorization';
				const has = (scope?: string) =>
					Boolean(
						policyQuery.data?.resources.some(resource => resource.id === mcpResourceId(key, scope))
					);
				if (endpoint) {
					if (!has()) return undefined;
					if (!has(endpoint)) return 'shared';
					return combines ? 'adds to shared' : 'overrides shared';
				}
				if (!has()) return undefined;
				const count = endpoints.filter(item => has(item)).length;
				if (!count) return undefined;
				return `${count} ${combines ? (count === 1 ? 'addition' : 'additions') : count === 1 ? 'override' : 'overrides'}`;
			}}
			sections={mcpPolicySections}
			policyKeys={mcpPolicySections.flatMap(section => section.keys)}
			yamlDescription={
				endpoint
					? `Read-only view of the ${endpoint} endpoint policies.`
					: 'Read-only view of mcp.policies.'
			}
			onSavePolicy={(next, key, value) => {
				ensureMcpPolicies(next, endpoint)[key] = value;
			}}
		/>
	);
}

// Policies that can reject unauthenticated requests on their own.
const authenticationPolicyKeys = [
	'apiKey',
	'basicAuth',
	'jwtAuth',
	'oidc',
	'mcpAuthentication',
	'extAuthz',
	'authorization'
];

export function PolicyCatalogPage(props: {
	title: string;
	description: string;
	actions?: ReactNode;
	beforePolicies?: ReactNode;
	schemaRoot: string;
	resourceKind: PolicyResourceKind;
	/** Maps a policy key to its resource ID; defaults to the key. */
	resourceId?: (key: PolicyKey) => string;
	/** A short note shown by the enabled chip, for example how the policy relates to another scope. */
	policyNote?: (key: PolicyKey) => string | undefined;
	sections: Array<{ title: string; keys: PolicyKey[] }>;
	policyKeys?: PolicyKey[];
	yamlDescription: string;
	policiesDisabled?: boolean;
	policiesDisabledReason?: string;
	managedLinks?: Partial<Record<PolicyKey, { to: string; summary: string }>>;
	onSavePolicy: (config: GatewayConfig, key: PolicyKey, value: unknown) => void;
}) {
	const policyQuery = useConfigResourcesByKind(props.resourceKind);
	const runtime = useRuntimeInfo();
	const hybrid = runtime.data?.ui.configStoreMode === 'hybrid';
	const upsertPolicy = useUpsertPolicyResource();
	const deleteResource = useDeleteConfigResource();
	const policyDataLoading = policyQuery.isLoading || runtime.isLoading;
	const policyDataError = policyQuery.error ?? runtime.error;
	const policyDataUnavailable =
		policyDataLoading || Boolean(policyDataError) || policyQuery.forbidden;
	const policiesDisabled = props.policiesDisabled ?? false;
	const [selected, setSelected] = useState<PolicyKey | null>(() => policyKeyFromHash());
	const llmKeyPolicy = props.resourceKind === 'llm.policy' && selected === 'apiKey';
	const legacyKeys = useConfigResourcesByKind('llm.apiKey', { enabled: llmKeyPolicy });
	const disableReason = !llmKeyPolicy
		? undefined
		: !legacyKeys.data
			? 'Cannot verify whether this policy has LLM-only keys.'
			: legacyKeys.data.resources.length
				? 'Remove the LLM-only keys on the API Keys page before deleting this policy.'
				: undefined;
	const pendingScrollRestore = useRef<{ x: number; y: number } | null>(null);
	const help = useSchemaHelp();
	const policyCatalog = useMemo(() => {
		const schemaKeys = help.objectProperties(['$defs', props.schemaRoot]) as PolicyKey[];
		const keys =
			props.policyKeys ??
			(schemaKeys.length > 0 ? schemaKeys : (Object.keys(policyUi) as PolicyKey[]));
		return keys.map(key => {
			const policyKey = key as PolicyKey;
			const ui = policyUi[policyKey];
			return {
				key: policyKey,
				title: ui?.title ?? titleFromKey(policyKey),
				description:
					help.propertyDescription(props.schemaRoot, [policyKey], 'Configured from schema.') ??
					'Configured from schema.',
				icon: ui?.icon ?? Shield,
				customEditor: ui?.customEditor
			};
		});
	}, [help, props.policyKeys, props.schemaRoot]);
	const policyResources = useMemo(() => {
		const byId = new Map(policyQuery.data?.resources.map(resource => [resource.id, resource]));
		return new Map(
			policyCatalog.flatMap(({ key }) => {
				const resource = byId.get(props.resourceId?.(key) ?? key);
				return resource ? [[key, resource] as const] : [];
			})
		);
	}, [policyQuery.data, policyCatalog, props.resourceId]);
	const policies = useMemo(
		() =>
			Object.fromEntries(
				[...policyResources].map(([key, resource]) => [key, resource.value])
			) as Record<string, unknown>,
		[policyResources]
	);
	const llm = props.resourceKind === 'llm.policy';
	const mcp = props.resourceKind === 'mcp.policy';
	const gateways = useConfigResourcesByKind('traffic.gateway', { enabled: llm || mcp });
	const settings = useConfigResourcesByKind(llm ? 'llm.settings' : 'mcp.settings', {
		enabled: llm || mcp
	});
	const featureGateways = useMemo(() => {
		if (!llm && !mcp) return [];
		if (!settings.data || !gateways.data) return null;
		const targets = gatewayTargets(gateways.data.resources);
		const refs = featureListenerRefs(settingsBySource(settings.data.resources).merged, targets);
		return refs.map(name => ({ name, policies: targets[name]?.listener }));
	}, [llm, mcp, settings.data, gateways.data]);
	function policyWarning(key: string, value: unknown) {
		if (llm && !policyDataUnavailable && featureGateways?.length)
			return authPolicyWarning(key, value, featureGateways);
	}
	const authenticationWarning = useMemo(() => {
		if (policyDataUnavailable) return null;
		if (!policyCatalog.some(policy => policy.key === 'requireAuthentication')) return null;
		if (!featureGateways) return null;
		if (
			featureGateways.length &&
			featureGateways.every(({ policies: listener }) =>
				authenticationPolicyKeys.some(key =>
					blocksAnonymous(key, (listener as Record<string, unknown> | undefined)?.[key])
				)
			)
		)
			return null;
		if (authenticationPolicyKeys.some(key => blocksAnonymous(key, policies[key]))) return null;
		const accepts = policies.requireAuthentication;
		if (Array.isArray(accepts) && accepts.length > 0) return null;
		if (Array.isArray(accepts)) {
			return {
				label: 'Public',
				tooltip: 'Require authentication allows unauthenticated requests.'
			};
		}
		if (authenticationPolicyKeys.some(key => policyEnabled(policies, key))) return null;
		return {
			label: 'No authentication',
			tooltip: 'Set Require authentication so requests must carry credentials.'
		};
	}, [policies, policyCatalog, policyDataUnavailable, featureGateways]);
	const selectedMeta = policyCatalog.find(policy => policy.key === selected);
	const selectedFileOwned = Boolean(selected && policyResources.get(selected)?.source === 'file');
	const diffConfig = useRawGatewayConfig({
		enabled: Boolean(selected) && !(hybrid && !selectedFileOwned)
	});
	const selectedId = selected ? (props.resourceId?.(selected) ?? selected) : undefined;
	const selectedRow = useLoadedRow(policyQuery.data?.resources, props.resourceKind, selectedId);
	const saving = upsertPolicy.isPending || deleteResource.isPending;
	const saveError = upsertPolicy.error?.message ?? deleteResource.error?.message ?? null;

	const policyItems = useMemo(() => {
		return policyCatalog.map(meta => ({
			...meta,
			enabled: policyEnabled(policies, meta.key),
			summary: policySummary(policies, meta.key),
			note: props.policyNote?.(meta.key)
		}));
	}, [policies, policyCatalog, props.policyNote]);
	const groupedPolicyItems = useMemo(() => {
		const byKey = new Map(policyItems.map(policy => [policy.key, policy]));
		const known = new Set(props.sections.flatMap(section => section.keys));
		const sections = props.sections
			.map(section => ({
				...section,
				policies: section.keys
					.map(key => byKey.get(key))
					.filter((policy): policy is NonNullable<typeof policy> => Boolean(policy))
					.sort(
						(a, b) =>
							Number(b.enabled) - Number(a.enabled) ||
							section.keys.indexOf(a.key) - section.keys.indexOf(b.key)
					)
			}))
			.filter(section => section.policies.length > 0);
		const otherPolicies = policyItems
			.filter(policy => !known.has(policy.key))
			.sort((a, b) => Number(b.enabled) - Number(a.enabled) || a.title.localeCompare(b.title));
		return otherPolicies.length
			? [...sections, { title: 'Other', keys: [], policies: otherPolicies }]
			: sections;
	}, [policyItems, props.sections]);

	useEffect(() => {
		function syncSelectedFromUrl() {
			resetFinishedSaves(upsertPolicy, deleteResource);
			setSelected(policyKeyFromHash());
		}
		window.addEventListener('hashchange', syncSelectedFromUrl);
		window.addEventListener('popstate', syncSelectedFromUrl);
		return () => {
			window.removeEventListener('hashchange', syncSelectedFromUrl);
			window.removeEventListener('popstate', syncSelectedFromUrl);
		};
	}, [deleteResource, upsertPolicy]);

	useLayoutEffect(() => {
		if (selected !== null) return;
		const scroll = pendingScrollRestore.current;
		if (!scroll) return;
		pendingScrollRestore.current = null;
		window.scrollTo(scroll.x, scroll.y);
	}, [selected]);

	function openPolicy(policyKey: PolicyKey) {
		resetFinishedSaves(upsertPolicy, deleteResource);
		setSelected(policyKey);
		setPolicyHash(policyKey, 'push');
	}

	function closePolicy() {
		resetFinishedSaves(upsertPolicy, deleteResource);
		pendingScrollRestore.current = { x: window.scrollX, y: window.scrollY };
		setSelected(null);
		setPolicyHash(null, 'replace');
	}

	return (
		<div className="page-stack">
			<PageHeader
				title={props.title}
				description={props.description}
				actions={
					<>
						{authenticationWarning ? (
							<Tooltip focusable content={authenticationWarning.tooltip}>
								<span className="key-validation warn">
									<TriangleAlert size={16} />
									{authenticationWarning.label}
								</span>
							</Tooltip>
						) : null}
						{props.actions}
					</>
				}
			/>
			{policyDataError ? (
				<StatusBanner state="bad" title="Configuration API unavailable">
					{policyDataError.message}
				</StatusBanner>
			) : policyQuery.forbidden ? (
				<StatusBanner state="warn" title="Policies are hidden">
					Your access does not include viewing these policies.
				</StatusBanner>
			) : null}
			{policyDataLoading ? <StatusBanner state="loading" title="Loading policies" /> : null}
			{saveError && !selected ? (
				<StatusBanner state="bad" title="Save failed">
					{saveError}
				</StatusBanner>
			) : null}
			{props.beforePolicies}
			{policiesDisabled ? (
				<StatusBanner state="warn" title={props.policiesDisabledReason ?? 'Policies disabled'} />
			) : null}
			{policyItems.map(({ key, title }) => {
				const warning = policyWarning(key, policies[key]);
				if (!warning) return null;
				return (
					<StatusBanner
						key={key}
						state="warn"
						title={warning.title}
						action={
							!policiesDisabled && <Button onClick={() => openPolicy(key)}>Edit {title}</Button>
						}
					>
						{warning.message}
					</StatusBanner>
				);
			})}

			<div className="policy-section-list">
				{groupedPolicyItems.map(section => (
					<section className="policy-page-section" key={section.title}>
						<h3>
							{section.title}
							{section.policies.some(policy => policy.enabled) ? (
								<span>{section.policies.filter(policy => policy.enabled).length} enabled</span>
							) : null}
						</h3>
						<div className="policy-list">
							{section.policies.map(policy => (
								<PolicyRow
									key={policy.key}
									policy={policy}
									managedLink={props.managedLinks?.[policy.key]}
									disabled={policiesDisabled || policyDataUnavailable}
									onOpen={openPolicy}
								/>
							))}
						</div>
					</section>
				))}
			</div>

			<Collapse
				ghost
				styles={{
					root: { marginBottom: 8 },
					header: {
						padding: '10px 0 8px',
						color: 'var(--muted)',
						fontSize: 13,
						fontWeight: 700,
						lineHeight: 'normal'
					}
				}}
				items={[
					{
						key: 'yaml',
						label: 'Current top-level policy YAML',
						children: (
							<>
								<p className="muted-copy">{props.yamlDescription}</p>
								<YamlBlock value={policies} />
							</>
						)
					}
				]}
			/>

			{selected && selectedMeta && !policiesDisabled && !policyDataUnavailable ? (
				<PolicyDrawer
					key={selected}
					disableReason={disableReason}
					policyKey={selected}
					title={selectedMeta.title}
					customEditor={selectedMeta.customEditor}
					policyValue={policies[selected] ?? null}
					policies={policies}
					help={help}
					schemaRoot={props.schemaRoot}
					saving={saving}
					saveError={saveError}
					config={diffConfig.data}
					databaseBacked={hybrid && !selectedFileOwned}
					warning={value => policyWarning(selected, value)}
					onClose={closePolicy}
					applySaveDiff={(next, value) => {
						props.onSavePolicy(next, selected, value);
					}}
					onSave={value => {
						upsertPolicy.mutate(
							{ kind: props.resourceKind, id: selectedId ?? selected, value, row: selectedRow },
							{ onSuccess: closePolicy }
						);
					}}
					onDisable={() => {
						deleteResource.mutate(
							{ kind: props.resourceKind, id: selectedId ?? selected, row: selectedRow },
							{ onSuccess: closePolicy }
						);
					}}
				/>
			) : null}
		</div>
	);
}

function PolicyRow(props: {
	policy: ComponentProps<typeof PolicyRowContent> & { key: PolicyKey };
	managedLink?: { to: string; summary: string };
	disabled?: boolean;
	onOpen: (policyKey: PolicyKey) => void;
}) {
	const { key, ...content } = props.policy;
	if (props.managedLink) {
		return (
			<Link className="policy-row" to={props.managedLink.to}>
				<PolicyRowContent {...content} summary={props.managedLink.summary} />
			</Link>
		);
	}
	return (
		<button
			type="button"
			className={content.enabled ? 'policy-row enabled' : 'policy-row'}
			disabled={props.disabled}
			onClick={() => props.onOpen(key)}
		>
			<PolicyRowContent {...content} />
		</button>
	);
}

function policyKeyFromHash(): PolicyKey | null {
	const raw = decodeURIComponent(window.location.hash.replace(/^#/, ''));
	if (!raw) return null;
	const policy = raw.startsWith('policy=') ? raw.slice('policy='.length) : raw;
	return policy ? (policy as PolicyKey) : null;
}

function setPolicyHash(policyKey: PolicyKey | null, mode: 'push' | 'replace') {
	const nextUrl = `${window.location.pathname}${window.location.search}${policyKey ? `#${encodeURIComponent(policyKey)}` : ''}`;
	if (nextUrl === `${window.location.pathname}${window.location.search}${window.location.hash}`)
		return;
	const scrollX = window.scrollX;
	const scrollY = window.scrollY;
	if (mode === 'push') {
		History.prototype.pushState.call(window.history, null, '', nextUrl);
	} else {
		History.prototype.replaceState.call(window.history, null, '', nextUrl);
	}
	window.scrollTo(scrollX, scrollY);
}
