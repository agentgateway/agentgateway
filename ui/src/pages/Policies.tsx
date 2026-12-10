import { Link } from '@tanstack/react-router';
import { Button, Collapse, Tag } from 'antd';
import { Shield } from 'lucide-react';
import type { ComponentType, ReactNode } from 'react';
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';

import type { PolicyResourceKind } from '@/api/configResourcesApi';
import { Dropdown, PageHeader, StatusBanner, YamlBlock } from '@/components/Primitives';
import { ensureLlm, ensureMcpPolicies } from '@/config';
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
import { tr, useAppLanguage } from '@/i18n';
import { mcpResourceId, splitMcpResourceId } from '@/mcp';
import { PolicyDrawer } from '@/policies/PolicyDrawer';
import { policyEnabled, policySummary } from '@/policies/policyUtils';
import { policyTitle, policyUi } from '@/policies/registry';
import type { PolicyKey } from '@/policies/types';
import { useSchemaHelp } from '@/schemaHelp';
import type { GatewayConfig } from '@/types';

function getLlmPolicySections(): Array<{ title: string; keys: PolicyKey[] }> {
	return [
		{
			title: tr('policies.sections.access'),
			keys: [
				'cors',
				'apiKey',
				'basicAuth',
				'jwtAuth',
				'oidc',
				'authorization',
				'extAuthz'
			] as PolicyKey[]
		},
		{ title: tr('policies.sections.safety'), keys: ['guardrails'] as PolicyKey[] },
		{
			title: tr('policies.sections.trafficShaping'),
			keys: ['localRateLimit', 'remoteRateLimit'] as PolicyKey[]
		},
		{ title: tr('policies.sections.mutation'), keys: ['transformations', 'extProc'] as PolicyKey[] }
	];
}

export function PoliciesPage() {
	const language = useAppLanguage();
	const sections = useMemo(() => {
		void language;
		return getLlmPolicySections();
	}, [language]);
	return (
		<PolicyCatalogPage
			title={tr('policies.llm.title')}
			description={tr('policies.llm.description')}
			schemaRoot="LocalLLMPolicy"
			resourceKind="llm.policy"
			sections={sections}
			yamlDescription={tr('policies.llm.yamlDescription')}
			managedLinks={{
				apiKey: { to: '/llm/keys', summary: tr('policies.llm.managedOnApiKeys') },
				guardrails: { to: '/llm/guardrails', summary: tr('policies.llm.managedOnGuardrails') }
			}}
			onSavePolicy={(next, key, value) => {
				const llm = ensureLlm(next);
				llm.policies ??= {};
				(llm.policies as Record<string, unknown>)[key] = value;
			}}
		/>
	);
}

function getMcpPolicySections(): Array<{ title: string; keys: PolicyKey[] }> {
	return [
		{
			title: tr('policies.sections.mcp'),
			keys: ['mcpAuthentication', 'mcpAuthorization', 'mcpGuardrails'] as PolicyKey[]
		},
		{
			title: tr('policies.sections.access'),
			keys: ['authorization', 'cors', 'extAuthz', 'jwtAuth'] as PolicyKey[]
		},
		{
			title: tr('policies.sections.trafficShaping'),
			keys: ['localRateLimit', 'remoteRateLimit'] as PolicyKey[]
		},
		{ title: tr('policies.sections.mutation'), keys: ['transformations', 'extProc'] as PolicyKey[] }
	];
}

export function McpPoliciesPage() {
	const language = useAppLanguage();
	const targetQuery = useConfigResourcesByKind('mcp.target');
	const policyQuery = useConfigResourcesByKind('mcp.policy');
	const settingsQuery = useConfigResourcesByKind('mcp.settings');
	const sections = useMemo(() => {
		void language;
		return getMcpPolicySections();
	}, [language]);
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
			title={tr('policies.mcp.title')}
			description={
				endpoint
					? tr('policies.mcp.endpointDescription', { endpoint })
					: endpoints.length
						? tr('policies.mcp.sharedDescription')
						: tr('policies.mcp.defaultDescription')
			}
			actions={
				endpoints.length ? (
					<div className="policy-scope">
						<span>{tr('policies.mcp.appliesTo')}</span>
						<Dropdown
							ariaLabel={tr('policies.mcp.appliesTo')}
							value={endpoint ?? ''}
							searchable={endpoints.length > 8}
							options={[
								{ value: '', label: tr('policies.mcp.allEndpoints') },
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
					if (!has(endpoint)) return tr('policies.mcp.noteShared');
					return combines
						? tr('policies.mcp.noteAddsToShared')
						: tr('policies.mcp.noteOverridesShared');
				}
				if (!has()) return undefined;
				const count = endpoints.filter(item => has(item)).length;
				if (!count) return undefined;
				return combines
					? tr('policies.mcp.noteAddition', { count })
					: tr('policies.mcp.noteOverride', { count });
			}}
			sections={sections}
			policyKeys={sections.flatMap(section => section.keys)}
			yamlDescription={
				endpoint
					? tr('policies.mcp.endpointYamlDescription', { endpoint })
					: tr('policies.mcp.defaultYamlDescription')
			}
			onSavePolicy={(next, key, value) => {
				ensureMcpPolicies(next, endpoint)[key] = value;
			}}
		/>
	);
}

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
			const fallbackDescription = tr('policies.catalog.configuredFromSchema');
			return {
				key: policyKey,
				title: policyTitle(policyKey),
				description:
					help.propertyDescription(props.schemaRoot, [policyKey], fallbackDescription) ??
					fallbackDescription,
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
			? [...sections, { title: tr('policies.sections.other'), keys: [], policies: otherPolicies }]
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
			<PageHeader title={props.title} description={props.description} actions={props.actions} />
			{policyDataError ? (
				<StatusBanner state="bad" title={tr('policies.catalog.configApiUnavailable')}>
					{policyDataError.message}
				</StatusBanner>
			) : policyQuery.forbidden ? (
				<StatusBanner state="warn" title={tr('policies.catalog.policiesHidden')}>
					{tr('policies.catalog.policiesHiddenBody')}
				</StatusBanner>
			) : null}
			{policyDataLoading ? (
				<StatusBanner state="loading" title={tr('policies.catalog.loadingPolicies')} />
			) : null}
			{saveError && !selected ? (
				<StatusBanner state="bad" title={tr('common.saveFailed')}>
					{saveError}
				</StatusBanner>
			) : null}
			{props.beforePolicies}
			{policiesDisabled ? (
				<StatusBanner
					state="warn"
					title={props.policiesDisabledReason ?? tr('policies.catalog.policiesDisabled')}
				/>
			) : null}

			<div className="policy-section-list">
				{groupedPolicyItems.map(section => (
					<section className="policy-page-section" key={section.title}>
						<h3>{section.title}</h3>
						<div className="policy-page-grid">
							{section.policies.map(policy => (
								<PolicyTile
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
						label: tr('policies.catalog.currentYamlLabel'),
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

function PolicyTile(props: {
	policy: {
		key: PolicyKey;
		title: string;
		enabled: boolean;
		summary: string;
		description: string;
		icon: ComponentType<{ size?: number }>;
	};
	managedLink?: { to: string; summary: string };
	disabled?: boolean;
	onOpen: (policyKey: PolicyKey) => void;
}) {
	const className = props.policy.enabled ? 'policy-tile enabled' : 'policy-tile';
	if (props.managedLink) {
		return (
			<Link className={className} to={props.managedLink.to}>
				<PolicyTileContent policy={props.policy} summary={props.managedLink.summary} />
			</Link>
		);
	}
	return (
		<Button
			className={className}
			disabled={props.disabled}
			onClick={() => props.onOpen(props.policy.key)}
		>
			<PolicyTileContent policy={props.policy} />
		</Button>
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

function PolicyTileContent(props: {
	policy: {
		title: string;
		enabled: boolean;
		summary: string;
		note?: string;
		description: string;
		icon: ComponentType<{ size?: number }>;
	};
	summary?: string;
}) {
	const Icon = props.policy.icon;
	const summary = props.summary ?? props.policy.summary;
	return (
		<>
			<div className="policy-tile-header">
				<span className="policy-icon">
					<Icon size={18} />
				</span>
				<span className="policy-tile-badges">
					{props.policy.note ? <Tag color="purple">{props.policy.note}</Tag> : null}
					{props.policy.enabled || !props.policy.note ? (
						<Tag color={props.policy.enabled ? 'success' : undefined}>
							{props.policy.enabled
								? tr('policies.catalog.statusEnabled')
								: tr('policies.catalog.statusDisabled')}
						</Tag>
					) : null}
				</span>
			</div>
			<strong>{props.policy.title}</strong>
			{summary ? <span>{summary}</span> : null}
			<small>{props.policy.description}</small>
		</>
	);
}
