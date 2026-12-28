import { Button, Tag } from 'antd';
import {
	Bot,
	Braces,
	Cable,
	ChevronRight,
	FileKey2,
	Fingerprint,
	GitBranch,
	KeyRound,
	LockKeyhole,
	Network,
	RefreshCw,
	Route,
	Save,
	Send,
	Server,
	Shield,
	ShieldCheck,
	SlidersHorizontal,
	Timer,
	Trash2,
	Workflow
} from 'lucide-react';
import type { ComponentType } from 'react';
import { useContext, useId, useMemo, useState } from 'react';

import { EditorValueContext } from '@/components/EditorContracts';
import {
	Drawer,
	DrawerChangedContext,
	DrawerSaveButton,
	EmptyState,
	ReasonButton,
	YamlBlock
} from '@/components/Primitives';
import { queryParam, writeQueryParam } from '@/drawerRouteState';
import { PolicyEditorBody, type PolicyEditorKind, usePolicyRaw } from '@/policies/PolicyDrawer';
import { policyEnabled, policySummary, titleFromKey } from '@/policies/policyUtils';
import { policyUi } from '@/policies/registry';
import { useSchemaHelp } from '@/schemaHelp';

type TrafficPolicySchemaRoot =
	| 'LocalGatewayPolicy'
	| 'LocalUIPolicy'
	| 'FilterOrPolicy'
	| 'TCPFilterOrPolicy'
	| 'LocalBackendPolicies'
	| 'LocalTCPBackendPolicies'
	| 'SimpleLocalBackendPolicies';

type TrafficPolicyMeta = {
	key: string;
	title: string;
	description: string;
	icon: ComponentType<{ size?: number }>;
	customEditor?: PolicyEditorKind;
};

type TrafficPolicyItem = TrafficPolicyMeta & {
	enabled: boolean;
	summary: string;
};

const trafficPolicySections: Array<{ title: string; keys: string[] }> = [
	{ title: 'Backend', keys: ['backendTLS', 'backendTunnel', 'backendAuth'] },
	{
		title: 'Security',
		keys: [
			'requireAuthentication',
			'cors',
			'apiKey',
			'basicAuth',
			'jwtAuth',
			'oidc',
			'authorization',
			'extAuthz',
			'csrf'
		]
	},
	{
		title: 'Mutation',
		keys: [
			'transformations',
			'extProc',
			'requestHeaderModifier',
			'responseHeaderModifier',
			'directResponse',
			'urlRewrite',
			'requestRedirect'
		]
	},
	{
		title: 'Shaping',
		keys: [
			'localRateLimit',
			'remoteRateLimit',
			'concurrencyLimit',
			'requestMirror',
			'retry',
			'timeout',
			'buffer'
		]
	},
	{
		title: 'AI',
		keys: ['mcpAuthorization', 'mcpGuardrails', 'mcpAuthentication', 'a2a', 'ai']
	},
	{ title: 'Routing', keys: ['health', 'inferenceRouting', 'http', 'tcp'] }
];

const trafficPolicyTitles: Record<string, string> = {
	a2a: 'A2A',
	ai: 'AI',
	backendAuth: 'Backend auth',
	backendTLS: 'Backend TLS',
	backendTunnel: 'Backend tunnel',
	csrf: 'CSRF',
	directResponse: 'Direct response',
	inferenceRouting: 'Inference routing',
	mcpAuthentication: 'MCP authentication',
	mcpAuthorization: 'MCP authorization',
	mcpGuardrails: 'MCP guardrails',

	requestMirror: 'Mirror',
	requestRedirect: 'Redirect',

	urlRewrite: 'URL rewrite'
};

const trafficPolicyIcons: Record<string, ComponentType<{ size?: number }>> = {
	a2a: Bot,
	ai: Bot,
	apiKey: KeyRound,
	authorization: ShieldCheck,
	backendAuth: LockKeyhole,
	backendTLS: FileKey2,
	backendTunnel: Cable,
	buffer: Server,
	cors: Workflow,
	directResponse: Send,
	extProc: SlidersHorizontal,
	health: RefreshCw,
	inferenceRouting: GitBranch,
	jwtAuth: FileKey2,
	localRateLimit: Timer,
	mcpAuthentication: KeyRound,
	mcpAuthorization: ShieldCheck,
	oidc: Fingerprint,
	remoteRateLimit: Braces,

	requestMirror: Network,
	requestRedirect: Route,

	urlRewrite: Route
};

export function TrafficPolicySection(props: {
	inline?: boolean;
	title: string;
	schemaRoot: TrafficPolicySchemaRoot;
	policies?: Record<string, unknown> | null;
	// Policies edited elsewhere in the enclosing form.
	exclude?: string[];
	onChange: (policies: Record<string, unknown> | null) => void;
}) {
	const help = useSchemaHelp();
	const instanceId = useId();
	const markChanged = useContext(DrawerChangedContext);
	const linkedPolicy = props.schemaRoot === 'LocalGatewayPolicy' ? queryParam('policy') : null;
	const [drawerOpen, setDrawerOpen] = useState(Boolean(linkedPolicy));
	const [selected, setSelected] = useState<string | null>(linkedPolicy);
	function backToPolicies() {
		if (linkedPolicy) writeQueryParam('policy', null, 'replace');
		setSelected(null);
	}
	const catalog = useMemo(() => {
		const exclude = new Set(props.exclude);
		const keys = help
			.objectProperties(['$defs', props.schemaRoot])
			.filter(key => !exclude.has(key));
		return keys.map(key => {
			const ui = (
				policyUi as Record<
					string,
					| {
							title: string;
							icon: ComponentType<{ size?: number }>;
							customEditor?: PolicyEditorKind;
					  }
					| undefined
				>
			)[key];
			return {
				key,
				title: trafficPolicyTitles[key] ?? ui?.title ?? titleFromKey(key),
				description:
					help.propertyDescription(props.schemaRoot, [key], 'Configured from schema.') ??
					'Configured from schema.',
				icon: trafficPolicyIcons[key] ?? ui?.icon ?? Shield,
				customEditor: ui?.customEditor
			};
		});
	}, [help, props.schemaRoot, props.exclude]);
	const items = useMemo(() => {
		return catalog.map(policy => ({
			...policy,
			enabled: policyEnabled(props.policies, policy.key),
			summary: policySummary(props.policies, policy.key)
		}));
	}, [catalog, props.policies]);
	const selectedMeta = items.find(item => item.key === selected);
	const enabled = items.filter(item => item.enabled);
	const grouped = useMemo(() => groupTrafficPolicies(items), [items]);

	function setPolicy(key: string, value: unknown) {
		const next = { ...(props.policies ?? {}) };
		if (value === undefined || value === null) delete next[key];
		else next[key] = value;
		props.onChange(Object.keys(next).length ? next : null);
		markChanged?.();
		backToPolicies();
	}

	function closeDrawer() {
		setDrawerOpen(false);
		backToPolicies();
	}

	const policyCatalog = (
		<TrafficPolicyCatalog
			title={props.title}
			grouped={grouped}
			policies={props.policies}
			onOpen={setSelected}
		/>
	);
	return (
		// Submits from the nested drawer reach enclosing forms through the portal.
		<section
			className={props.inline ? undefined : 'traffic-policy-section'}
			onSubmit={event => event.stopPropagation()}
		>
			{props.inline ? (
				policyCatalog
			) : (
				<Button
					className="traffic-policy-summary"
					type="text"
					block
					onClick={() => setDrawerOpen(true)}
				>
					<span className="policy-form-section-icon">
						<Shield size={17} />
					</span>
					<span>
						<strong>{props.title}</strong>
						<small>
							{enabled.length
								? enabled
										.map(policy => `${policy.title}${policy.summary ? `: ${policy.summary}` : ''}`)
										.join(' · ')
								: 'No policies configured'}
						</small>
					</span>
					<ChevronRight size={17} />
				</Button>
			)}
			{selectedMeta ? (
				<TrafficPolicyEditorDrawer
					key={selectedMeta.key}
					formId={`traffic-policy-editor-${sanitizePolicyFormId(instanceId)}-${sanitizePolicyFormId(props.schemaRoot)}-${sanitizePolicyFormId(selectedMeta.key)}`}
					policy={selectedMeta}
					schemaRoot={props.schemaRoot}
					policies={props.policies}
					onBack={backToPolicies}
					onClose={closeDrawer}
					onSave={value => setPolicy(selectedMeta.key, value)}
				/>
			) : drawerOpen ? (
				<Drawer
					key="catalog"
					title={props.title}
					variant="nested"
					onBack={closeDrawer}
					onClose={closeDrawer}
				>
					{policyCatalog}
				</Drawer>
			) : null}
		</section>
	);
}

function TrafficPolicyCatalog(props: {
	title: string;
	grouped: Array<{ title: string; policies: TrafficPolicyItem[] }>;
	policies?: Record<string, unknown> | null;
	onOpen: (key: string) => void;
}) {
	return (
		<div className="traffic-policy-drawer-stack">
			{props.grouped.length ? (
				props.grouped.map(section => (
					<section
						className="policy-page-section traffic-policy-catalog-section"
						key={section.title}
					>
						<h3>{section.title}</h3>
						<div className="traffic-policy-catalog-grid">
							{section.policies.map(policy => (
								<TrafficPolicyTile key={policy.key} policy={policy} onOpen={props.onOpen} />
							))}
						</div>
					</section>
				))
			) : (
				<EmptyState
					title="No policy fields"
					description="No schema properties are available for this policy object."
				/>
			)}
			{props.policies ? (
				<details className="nested-details">
					<summary>Current policy YAML</summary>
					<YamlBlock value={props.policies} />
				</details>
			) : null}
		</div>
	);
}

function TrafficPolicyTile(props: { policy: TrafficPolicyItem; onOpen: (key: string) => void }) {
	const Icon = props.policy.icon;
	return (
		<Button
			className={
				props.policy.enabled ? 'traffic-policy-list-item enabled' : 'traffic-policy-list-item'
			}
			block
			onClick={() => props.onOpen(props.policy.key)}
		>
			<span className="policy-icon">
				<Icon size={17} />
			</span>
			<span>
				<strong>{props.policy.title}</strong>
				<small>{props.policy.summary || props.policy.description}</small>
			</span>
			<Tag color={props.policy.enabled ? 'success' : undefined}>
				{props.policy.enabled ? 'enabled' : 'disabled'}
			</Tag>
		</Button>
	);
}

function TrafficPolicyEditorDrawer(props: {
	formId: string;
	policy: TrafficPolicyItem;
	schemaRoot: TrafficPolicySchemaRoot;
	policies?: Record<string, unknown> | null;
	onBack: () => void;
	onClose: () => void;
	onSave: (value: unknown) => void;
}) {
	const enabled = policyEnabled(props.policies, props.policy.key);
	const policy = usePolicyRaw({
		formId: props.formId,
		policyValue: props.policies?.[props.policy.key] ?? null,
		schemaPath: ['$defs', props.schemaRoot, 'properties', props.policy.key],
		onSave: props.onSave
	});
	return (
		<Drawer
			title={props.policy.title}
			variant="nested"
			backLabel="Back to policies"
			onBack={props.onBack}
			onClose={props.onClose}
			raw={props.policy.customEditor ? policy.raw : undefined}
			headerActions={
				enabled && (
					<ReasonButton
						danger
						aria-label="Delete policy"
						tooltip="Delete policy"
						icon={<Trash2 size={17} />}
						onClick={() => props.onSave(null)}
					/>
				)
			}
			footer={
				<DrawerSaveButton onClick={policy.submit}>
					<Save size={16} />
					Save
				</DrawerSaveButton>
			}
		>
			<EditorValueContext.Provider value={policy.report}>
				<TrafficPolicyEditor
					key={JSON.stringify(policy.value ?? null)}
					formId={props.formId}
					policy={props.policy}
					schemaRoot={props.schemaRoot}
					value={policy.value}
					onSave={props.onSave}
				/>
			</EditorValueContext.Provider>
		</Drawer>
	);
}

function TrafficPolicyEditor(props: {
	formId?: string;
	policy: TrafficPolicyItem;
	schemaRoot: TrafficPolicySchemaRoot;
	value: unknown;
	onSave: (value: unknown) => void;
}) {
	const help = useSchemaHelp();
	return (
		<div className="traffic-policy-drawer-stack">
			<PolicyEditorBody
				formId={props.formId}
				policyKey={props.policy.key}
				customEditor={props.policy.customEditor}
				policyValue={props.value}
				help={help}
				saving={false}
				schemaRoot={props.schemaRoot}
				onSave={props.onSave}
			/>
		</div>
	);
}

function sanitizePolicyFormId(value: string) {
	return value.replace(/[^A-Za-z0-9_-]+/g, '-');
}

function groupTrafficPolicies(items: TrafficPolicyItem[]) {
	const byKey = new Map(items.map(policy => [policy.key, policy]));
	const known = new Set(trafficPolicySections.flatMap(section => section.keys));
	const sections = trafficPolicySections
		.map(section => ({
			title: section.title,
			policies: section.keys
				.map(key => byKey.get(key))
				.filter((policy): policy is TrafficPolicyItem => Boolean(policy))
				.sort(
					(a, b) =>
						Number(b.enabled) - Number(a.enabled) ||
						section.keys.indexOf(a.key) - section.keys.indexOf(b.key)
				)
		}))
		.filter(section => section.policies.length > 0);
	const other = items
		.filter(policy => !known.has(policy.key))
		.sort((a, b) => Number(b.enabled) - Number(a.enabled) || a.title.localeCompare(b.title));
	return other.length ? [...sections, { title: 'Other', policies: other }] : sections;
}
