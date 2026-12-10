import { Button, Tag } from 'antd';
import {
	Bot,
	Braces,
	Cable,
	ChevronRight,
	Clock3,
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
import { useMemo, useState } from 'react';

import { EditorValueContext } from '@/components/EditorContracts';
import { Drawer, DrawerSaveButton, EmptyState, Tooltip, YamlBlock } from '@/components/Primitives';
import { tr } from '@/i18n';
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
	| 'LocalTCPBackendPolicies';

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

type TrafficPolicySectionId =
	| 'backend'
	| 'security'
	| 'mutation'
	| 'shaping'
	| 'ai'
	| 'routing'
	| 'other';

const trafficPolicySections: Array<{ id: TrafficPolicySectionId; keys: string[] }> = [
	{ id: 'backend', keys: ['backendTLS', 'backendTunnel', 'backendAuth'] },
	{
		id: 'security',
		keys: ['cors', 'apiKey', 'basicAuth', 'jwtAuth', 'oidc', 'authorization', 'extAuthz', 'csrf']
	},
	{
		id: 'mutation',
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
		id: 'shaping',
		keys: ['localRateLimit', 'remoteRateLimit', 'requestMirror', 'retry', 'timeout', 'buffer']
	},
	{
		id: 'ai',
		keys: ['mcpAuthorization', 'mcpGuardrails', 'mcpAuthentication', 'a2a', 'ai']
	},
	{ id: 'routing', keys: ['health', 'inferenceRouting', 'http', 'tcp'] }
];

function trafficPolicySectionTitle(id: TrafficPolicySectionId): string {
	switch (id) {
		case 'backend':
			return tr('mcpTraffic.policies.sections.backend');
		case 'security':
			return tr('mcpTraffic.policies.sections.security');
		case 'mutation':
			return tr('mcpTraffic.policies.sections.mutation');
		case 'shaping':
			return tr('mcpTraffic.policies.sections.shaping');
		case 'ai':
			return tr('mcpTraffic.policies.sections.ai');
		case 'routing':
			return tr('mcpTraffic.policies.sections.routing');
		case 'other':
			return tr('mcpTraffic.policies.sections.other');
	}
}

function trafficPolicyTitle(key: string): string | undefined {
	switch (key) {
		case 'a2a':
			return tr('mcpTraffic.policies.titles.a2a');
		case 'ai':
			return tr('mcpTraffic.policies.titles.ai');
		case 'apiKey':
			return tr('mcpTraffic.policies.titles.apiKey');
		case 'authorization':
			return tr('mcpTraffic.policies.titles.authorization');
		case 'backendAuth':
			return tr('mcpTraffic.policies.titles.backendAuth');
		case 'backendTLS':
			return tr('mcpTraffic.policies.titles.backendTLS');
		case 'backendTunnel':
			return tr('mcpTraffic.policies.titles.backendTunnel');
		case 'basicAuth':
			return tr('mcpTraffic.policies.titles.basicAuth');
		case 'buffer':
			return tr('mcpTraffic.policies.titles.buffer');
		case 'compression':
			return tr('mcpTraffic.policies.titles.compression');
		case 'concurrencyLimit':
			return tr('mcpTraffic.policies.titles.concurrencyLimit');
		case 'cors':
			return tr('mcpTraffic.policies.titles.cors');
		case 'csrf':
			return tr('mcpTraffic.policies.titles.csrf');
		case 'delay':
			return tr('mcpTraffic.policies.titles.delay');
		case 'directResponse':
			return tr('mcpTraffic.policies.titles.directResponse');
		case 'extAuthz':
			return tr('mcpTraffic.policies.titles.extAuthz');
		case 'extProc':
			return tr('mcpTraffic.policies.titles.extProc');
		case 'health':
			return tr('mcpTraffic.policies.titles.health');
		case 'http':
			return tr('mcpTraffic.policies.titles.http');
		case 'inferenceRouting':
			return tr('mcpTraffic.policies.titles.inferenceRouting');
		case 'jwtAuth':
			return tr('mcpTraffic.policies.titles.jwtAuth');
		case 'localRateLimit':
			return tr('mcpTraffic.policies.titles.localRateLimit');
		case 'mcpAuthentication':
			return tr('mcpTraffic.policies.titles.mcpAuthentication');
		case 'mcpAuthorization':
			return tr('mcpTraffic.policies.titles.mcpAuthorization');
		case 'mcpGuardrails':
			return tr('mcpTraffic.policies.titles.mcpGuardrails');
		case 'oidc':
			return tr('mcpTraffic.policies.titles.oidc');
		case 'remoteRateLimit':
			return tr('mcpTraffic.policies.titles.remoteRateLimit');
		case 'requestHeaderModifier':
			return tr('mcpTraffic.policies.titles.requestHeaderModifier');
		case 'requestMirror':
			return tr('mcpTraffic.policies.titles.requestMirror');
		case 'requestRedirect':
			return tr('mcpTraffic.policies.titles.requestRedirect');
		case 'responseHeaderModifier':
			return tr('mcpTraffic.policies.titles.responseHeaderModifier');
		case 'retry':
			return tr('mcpTraffic.policies.titles.retry');
		case 'sessionAffinity':
			return tr('mcpTraffic.policies.titles.sessionAffinity');
		case 'substrateEgress':
			return tr('mcpTraffic.policies.titles.substrateEgress');
		case 'substrateIngress':
			return tr('mcpTraffic.policies.titles.substrateIngress');
		case 'tcp':
			return tr('mcpTraffic.policies.titles.tcp');
		case 'timeout':
			return tr('mcpTraffic.policies.titles.timeout');
		case 'transformations':
			return tr('mcpTraffic.policies.titles.transformations');
		case 'urlRewrite':
			return tr('mcpTraffic.policies.titles.urlRewrite');
		default:
			return undefined;
	}
}

const trafficPolicyIcons: Record<string, ComponentType<{ size?: number }>> = {
	a2a: Bot,
	ai: Bot,
	apiKey: KeyRound,
	authorization: ShieldCheck,
	backendAuth: LockKeyhole,
	backendTLS: FileKey2,
	backendTunnel: Cable,
	basicAuth: LockKeyhole,
	buffer: Server,
	cors: Workflow,
	csrf: Shield,
	directResponse: Send,
	extAuthz: ShieldCheck,
	extProc: SlidersHorizontal,
	health: RefreshCw,
	inferenceRouting: GitBranch,
	jwtAuth: FileKey2,
	localRateLimit: Timer,
	mcpAuthentication: KeyRound,
	mcpAuthorization: ShieldCheck,
	mcpGuardrails: Shield,
	oidc: Fingerprint,
	remoteRateLimit: Braces,
	requestHeaderModifier: SlidersHorizontal,
	requestMirror: Network,
	requestRedirect: Route,
	responseHeaderModifier: SlidersHorizontal,
	retry: RefreshCw,
	timeout: Clock3,
	transformations: Braces,
	urlRewrite: Route
};

export function TrafficPolicySection(props: {
	title: string;
	schemaRoot: TrafficPolicySchemaRoot;
	policies?: Record<string, unknown> | null;
	onChange: (policies: Record<string, unknown> | null) => void;
}) {
	const help = useSchemaHelp();
	const [drawerOpen, setDrawerOpen] = useState(false);
	const [selected, setSelected] = useState<string | null>(null);
	const catalog = useMemo(() => {
		return help.objectProperties(['$defs', props.schemaRoot]).map(key => {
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
			const fallbackDescription = tr('mcpTraffic.policies.configuredFromSchema');
			return {
				key,
				title: trafficPolicyTitle(key) ?? ui?.title ?? titleFromKey(key),
				description:
					help.propertyDescription(props.schemaRoot, [key], fallbackDescription) ??
					fallbackDescription,
				icon: trafficPolicyIcons[key] ?? ui?.icon ?? Shield,
				customEditor: ui?.customEditor
			};
		});
	}, [help, props.schemaRoot]);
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
		setSelected(null);
	}

	function closeDrawer() {
		setDrawerOpen(false);
		setSelected(null);
	}

	return (
		<section className="traffic-policy-section">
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
									.map(policy =>
										policy.summary
											? tr('mcpTraffic.policies.summaryItem', {
													title: policy.title,
													summary: policy.summary
												})
											: policy.title
									)
									.join(' · ')
							: tr('mcpTraffic.policies.noPoliciesConfigured')}
					</small>
				</span>
				<ChevronRight size={17} />
			</Button>

			{drawerOpen && selectedMeta ? (
				<TrafficPolicyEditorDrawer
					key={selectedMeta.key}
					formId={`traffic-policy-editor-${sanitizePolicyFormId(props.schemaRoot)}-${sanitizePolicyFormId(selectedMeta.key)}`}
					policy={selectedMeta}
					schemaRoot={props.schemaRoot}
					policies={props.policies}
					onBack={() => setSelected(null)}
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
					<TrafficPolicyCatalog
						title={props.title}
						grouped={grouped}
						policies={props.policies}
						onOpen={setSelected}
					/>
				</Drawer>
			) : null}
		</section>
	);
}

function TrafficPolicyCatalog(props: {
	title: string;
	grouped: Array<{ id: TrafficPolicySectionId; title: string; policies: TrafficPolicyItem[] }>;
	policies?: Record<string, unknown> | null;
	onOpen: (key: string) => void;
}) {
	return (
		<div className="traffic-policy-drawer-stack">
			{props.grouped.length ? (
				props.grouped.map(section => (
					<section className="policy-page-section traffic-policy-catalog-section" key={section.id}>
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
					title={tr('mcpTraffic.policies.noPolicyFieldsTitle')}
					description={tr('mcpTraffic.policies.noPolicyFieldsDescription')}
				/>
			)}
			{props.policies ? (
				<details className="nested-details">
					<summary>{tr('mcpTraffic.policies.currentPolicyYaml')}</summary>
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
				{props.policy.enabled
					? tr('mcpTraffic.policies.statusEnabled')
					: tr('mcpTraffic.policies.statusDisabled')}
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
			backLabel={tr('mcpTraffic.policies.backToPolicies')}
			onBack={props.onBack}
			onClose={props.onClose}
			raw={props.policy.customEditor ? policy.raw : undefined}
			headerActions={
				<Tooltip
					content={
						enabled
							? tr('mcpTraffic.policies.deletePolicy')
							: tr('mcpTraffic.policies.policyNotEnabled')
					}
				>
					<Button
						danger
						aria-label={tr('mcpTraffic.policies.deletePolicy')}
						disabled={!enabled}
						icon={<Trash2 size={17} />}
						onClick={() => props.onSave(null)}
					/>
				</Tooltip>
			}
			footer={
				<DrawerSaveButton onClick={policy.submit}>
					<Save size={16} />
					{tr('common.save')}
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
			id: section.id,
			title: trafficPolicySectionTitle(section.id),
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
	return other.length
		? [
				...sections,
				{ id: 'other' as const, title: trafficPolicySectionTitle('other'), policies: other }
			]
		: sections;
}
