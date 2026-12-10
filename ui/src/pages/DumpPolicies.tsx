import { Button, Table, Tag } from 'antd';
import { Eye, ShieldCheck } from 'lucide-react';

import {
	Drawer,
	EmptyState,
	PageHeader,
	Panel,
	StatusBanner,
	Tooltip,
	YamlBlock
} from '@/components/Primitives';
import { useStickyQueryParam } from '@/drawerRouteState';
import { useConfigDumpMode, useRuntimeInfo } from '@/hooks';
import { ReadonlyModeBanner } from '@/pages/traffic/TrafficConfigDumpPanel';

type TargetedPolicy = {
	key: string;
	name?: { kind?: string; namespace?: string; name?: string } | null;
	target?: unknown;
	policy?: unknown;
	inheritance?: unknown;
	[key: string]: unknown;
};

export function DumpPoliciesPage() {
	const mode = useConfigDumpMode();
	const runtime = useRuntimeInfo();
	const runtimeUi = runtime.data?.ui;
	const hybrid = runtimeUi?.configStoreMode === 'hybrid';
	const xds = runtimeUi?.gatewayMode === 'xds';
	const [selectedKey, setSelectedKey] = useStickyQueryParam('policy');
	const dumpMode = mode.data?.mode === 'dump';
	const policies = (mode.data?.dump?.policies ?? []).filter(isTargetedPolicy);
	const selectedPolicy = policies.find(policy => policy.key === selectedKey);

	return (
		<div className="page-stack">
			<PageHeader
				title="Policies"
				description="Read-only top-level policies from the active gateway dump."
			/>
			{dumpMode ? <ReadonlyModeBanner /> : null}

			<Panel>
				{mode.isLoading || runtime.isLoading ? (
					<StatusBanner state="loading" title="Loading runtime policies" />
				) : mode.error ? (
					<StatusBanner state="bad" title="Config dump unavailable">
						{mode.error.message}
					</StatusBanner>
				) : !dumpMode && !runtimeUi ? (
					<StatusBanner state="bad" title="Config dump unavailable">
						The gateway's runtime info couldn't be read.
					</StatusBanner>
				) : !dumpMode && xds ? (
					<StatusBanner state="bad" title="Config dump unavailable">
						The gateway gets its config over XDS, but its config dump couldn't be read.
					</StatusBanner>
				) : !dumpMode ? (
					<StatusBanner state="info" title="Only available with XDS">
						This gateway runs from {hybrid ? 'a config file and a database' : 'a config file'}.
						Top-level runtime policies appear here when the gateway gets its config over XDS.
					</StatusBanner>
				) : !policies.length ? (
					<EmptyState
						title="No top-level policies"
						description="No top-level policies are present in the active gateway dump."
					/>
				) : (
					<Table<TargetedPolicy>
						rowKey="key"
						scroll={{ x: 860 }}
						locale={{ emptyText: 'No top-level policies' }}
						dataSource={policies}
						pagination={false}
						columns={[
							{
								title: 'Name',
								key: 'name',
								render: (_, policy) => (
									<div className="resource-name-cell">
										<strong>{policyName(policy)}</strong>
										<small>{policy.name?.kind ?? 'Policy'}</small>
									</div>
								)
							},
							{
								title: 'Target',
								key: 'target',
								render: (_, policy) => policyTargetLabel(policy.target)
							},
							{
								title: 'Type',
								key: 'type',
								render: (_, policy) => <Tag>{policyTypeLabel(policy.policy)}</Tag>
							},
							{
								title: 'Inheritance',
								key: 'inheritance',
								render: (_, policy) => policyInheritanceLabel(policy.inheritance)
							},
							{
								key: 'actions',
								onHeaderCell: () => ({ 'aria-label': 'Actions' }),
								align: 'right',
								render: (_, policy) => (
									<Tooltip content="View policy">
										<Button
											aria-label={`View ${policyName(policy)}`}
											icon={<Eye size={16} />}
											onClick={() => setSelectedKey(policy.key)}
										/>
									</Tooltip>
								)
							}
						]}
					/>
				)}
			</Panel>

			{selectedPolicy ? (
				<Drawer
					title={policyName(selectedPolicy)}
					headerActions={
						<Tag icon={<ShieldCheck size={14} />}>{policyTypeLabel(selectedPolicy.policy)}</Tag>
					}
					onClose={() => setSelectedKey(null)}
				>
					<div className="drawer-summary-list">
						<div>
							<span>Target</span>
							<strong>{policyTargetLabel(selectedPolicy.target)}</strong>
						</div>
						<div>
							<span>Type</span>
							<strong>{policyTypeLabel(selectedPolicy.policy)}</strong>
						</div>
					</div>
					<FieldLabel>Policy YAML</FieldLabel>
					<YamlBlock value={selectedPolicy} />
				</Drawer>
			) : null}
		</div>
	);
}

function FieldLabel(props: { children: string }) {
	return <h4 className="field-label">{props.children}</h4>;
}

function policyName(policy: TargetedPolicy) {
	return policy.name ? `${policy.name.namespace}/${policy.name.name}` : policy.key;
}

function policyInheritanceLabel(value: unknown) {
	return typeof value === 'string' && value ? value : 'default';
}

function policyTypeLabel(policy: unknown) {
	if (!policy || typeof policy !== 'object') return 'policy';
	const record = policy as Record<string, unknown>;
	const outer = firstPolicyKey(record);
	const inner = outer ? record[outer] : null;
	if (inner && typeof inner === 'object') {
		const child = firstPolicyKey(inner as Record<string, unknown>);
		return child ?? outer;
	}
	return outer ?? 'policy';
}

function firstPolicyKey(record: Record<string, unknown>) {
	return Object.keys(record).find(key => !policyMetadataKeys.has(key));
}

const policyMetadataKeys = new Set(['phase', 'inheritance']);

function isTargetedPolicy(value: unknown): value is TargetedPolicy {
	return Boolean(
		value && typeof value === 'object' && typeof (value as { key?: unknown }).key === 'string'
	);
}

function policyTargetLabel(target: unknown) {
	if (!target || typeof target !== 'object') return 'unknown target';
	const record = target as Record<string, unknown>;
	if ('gateway' in record) return gatewayTargetLabel(record.gateway);
	if ('route' in record) return routeTargetLabel(record.route);
	if ('backend' in record) return backendTargetLabel(record.backend);
	if ('listenerSet' in record) return listenerSetTargetLabel(record.listenerSet);
	return 'target';
}

function gatewayTargetLabel(value: unknown) {
	const gateway = value as {
		gatewayName?: string;
		gatewayNamespace?: string;
		listenerName?: string | null;
	} | null;
	if (!gateway) return 'Gateway';
	const listener = gateway.listenerName ? ` · ${gateway.listenerName}` : '';
	return `Gateway ${gateway.gatewayNamespace ?? 'default'}/${gateway.gatewayName ?? 'gateway'}${listener}`;
}

function routeTargetLabel(value: unknown) {
	const route = value as {
		namespace?: string;
		name?: string;
		ruleName?: string | null;
		kind?: string | null;
	} | null;
	if (!route) return 'Route';
	const kind = route.kind ? `${route.kind} ` : 'Route ';
	const rule = route.ruleName ? ` · ${route.ruleName}` : '';
	return `${kind}${route.namespace ?? 'default'}/${route.name ?? 'route'}${rule}`;
}

function backendTargetLabel(value: unknown) {
	if (typeof value === 'string') return `Backend ${value}`;
	if (!value || typeof value !== 'object') return 'Backend';
	const backend = value as Record<string, unknown>;
	if ('backend' in backend) {
		const named = backend.backend as {
			namespace?: string;
			name?: string;
			section?: string | null;
		} | null;
		const section = named?.section ? ` · ${named.section}` : '';
		return `Backend ${named?.namespace ?? 'default'}/${named?.name ?? 'backend'}${section}`;
	}
	if ('service' in backend) {
		const service = backend.service as {
			namespace?: string;
			hostname?: string;
			port?: number | null;
		} | null;
		return `Service ${service?.namespace ?? 'default'}/${service?.hostname ?? 'service'}${service?.port ? `:${service.port}` : ''}`;
	}
	return 'Backend';
}

function listenerSetTargetLabel(value: unknown) {
	const listenerSet = value as {
		namespace?: string;
		name?: string;
		section?: string | null;
	} | null;
	if (!listenerSet) return 'ListenerSet';
	const section = listenerSet.section ? ` · ${listenerSet.section}` : '';
	return `ListenerSet ${listenerSet.namespace ?? 'default'}/${listenerSet.name ?? 'listener-set'}${section}`;
}
