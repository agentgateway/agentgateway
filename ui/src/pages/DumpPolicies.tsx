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
import { useConfigDumpMode } from '@/hooks';
import { tr } from '@/i18n';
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
	const [selectedKey, setSelectedKey] = useStickyQueryParam('policy');
	const dumpMode = mode.data?.mode === 'dump';
	const policies = (mode.data?.dump?.policies ?? []).filter(isTargetedPolicy);
	const selectedPolicy = policies.find(policy => policy.key === selectedKey);

	return (
		<div className="page-stack">
			<PageHeader
				title={tr('nav.policies')}
				description={tr('mcpTraffic.dumpPolicies.description')}
			/>
			<ReadonlyModeBanner />

			<Panel>
				{mode.isLoading ? (
					<StatusBanner state="loading" title={tr('mcpTraffic.dumpPolicies.loading')} />
				) : mode.error ? (
					<StatusBanner state="bad" title={tr('mcpTraffic.shared.configDumpUnavailable')}>
						{mode.error.message}
					</StatusBanner>
				) : !dumpMode ? (
					<StatusBanner state="warn" title={tr('mcpTraffic.dumpPolicies.unavailableTitle')}>
						{tr('mcpTraffic.dumpPolicies.unavailableDescription')}
					</StatusBanner>
				) : !policies.length ? (
					<EmptyState
						title={tr('mcpTraffic.dumpPolicies.emptyTitle')}
						description={tr('mcpTraffic.dumpPolicies.emptyDescription')}
					/>
				) : (
					<Table<TargetedPolicy>
						rowKey="key"
						scroll={{ x: 860 }}
						locale={{ emptyText: tr('mcpTraffic.dumpPolicies.emptyTitle') }}
						dataSource={policies}
						pagination={false}
						columns={[
							{
								title: tr('mcpTraffic.shared.name'),
								key: 'name',
								render: (_, policy) => (
									<div className="resource-name-cell">
										<strong>{policyName(policy)}</strong>
										<small>{policy.name?.kind ?? tr('mcpTraffic.dumpPolicies.defaultKind')}</small>
									</div>
								)
							},
							{
								title: tr('mcpTraffic.shared.target'),
								key: 'target',
								render: (_, policy) => policyTargetLabel(policy.target)
							},
							{
								title: tr('mcpTraffic.shared.type'),
								key: 'type',
								render: (_, policy) => <Tag>{policyTypeLabel(policy.policy)}</Tag>
							},
							{
								title: tr('mcpTraffic.dumpPolicies.inheritance'),
								key: 'inheritance',
								render: (_, policy) => policyInheritanceLabel(policy.inheritance)
							},
							{
								key: 'actions',
								onHeaderCell: () => ({ 'aria-label': tr('mcpTraffic.shared.actions') }),
								align: 'right',
								render: (_, policy) => {
									const label =
										policyName(policy).trim() || tr('mcpTraffic.dumpPolicies.defaultKind');
									return (
										<Tooltip content={tr('mcpTraffic.dumpPolicies.viewPolicy')}>
											<Button
												aria-label={tr('mcpTraffic.dumpPolicies.viewPolicyAria', { name: label })}
												icon={<Eye size={16} />}
												onClick={() => setSelectedKey(policy.key)}
											/>
										</Tooltip>
									);
								}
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
							<span>{tr('mcpTraffic.shared.target')}</span>
							<strong>{policyTargetLabel(selectedPolicy.target)}</strong>
						</div>
						<div>
							<span>{tr('mcpTraffic.shared.type')}</span>
							<strong>{policyTypeLabel(selectedPolicy.policy)}</strong>
						</div>
					</div>
					<FieldLabel>{tr('mcpTraffic.dumpPolicies.policyYaml')}</FieldLabel>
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
	return typeof value === 'string' && value
		? value
		: tr('mcpTraffic.dumpPolicies.defaultInheritance');
}

function policyTypeLabel(policy: unknown) {
	if (!policy || typeof policy !== 'object') return tr('mcpTraffic.dumpPolicies.defaultType');
	const record = policy as Record<string, unknown>;
	const outer = firstPolicyKey(record);
	const inner = outer ? record[outer] : null;
	if (inner && typeof inner === 'object') {
		const child = firstPolicyKey(inner as Record<string, unknown>);
		return child ?? outer;
	}
	return outer ?? tr('mcpTraffic.dumpPolicies.defaultType');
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
	if (!target || typeof target !== 'object') return tr('mcpTraffic.dumpPolicies.unknownTarget');
	const record = target as Record<string, unknown>;
	if ('gateway' in record) return gatewayTargetLabel(record.gateway);
	if ('route' in record) return routeTargetLabel(record.route);
	if ('backend' in record) return backendTargetLabel(record.backend);
	if ('listenerSet' in record) return listenerSetTargetLabel(record.listenerSet);
	return tr('mcpTraffic.dumpPolicies.fallbackTarget');
}

function gatewayTargetLabel(value: unknown) {
	const gateway = value as {
		gatewayName?: string;
		gatewayNamespace?: string;
		listenerName?: string | null;
	} | null;
	if (!gateway) return tr('mcpTraffic.dumpPolicies.targetGateway');
	const listener = gateway.listenerName ? ` · ${gateway.listenerName}` : '';
	return tr('mcpTraffic.dumpPolicies.targetGatewayRef', {
		ref: `${gateway.gatewayNamespace ?? 'default'}/${gateway.gatewayName ?? 'gateway'}${listener}`
	});
}

function routeTargetLabel(value: unknown) {
	const route = value as {
		namespace?: string;
		name?: string;
		ruleName?: string | null;
		kind?: string | null;
	} | null;
	if (!route) return tr('mcpTraffic.dumpPolicies.targetRoute');
	const rule = route.ruleName ? ` · ${route.ruleName}` : '';
	const ref = `${route.namespace ?? 'default'}/${route.name ?? 'route'}${rule}`;
	return route.kind
		? `${route.kind} ${ref}`
		: tr('mcpTraffic.dumpPolicies.targetRouteRef', { ref });
}

function backendTargetLabel(value: unknown) {
	if (typeof value === 'string') {
		return tr('mcpTraffic.dumpPolicies.targetBackendRef', { ref: value });
	}
	if (!value || typeof value !== 'object') return tr('mcpTraffic.dumpPolicies.targetBackend');
	const backend = value as Record<string, unknown>;
	if ('backend' in backend) {
		const named = backend.backend as {
			namespace?: string;
			name?: string;
			section?: string | null;
		} | null;
		const section = named?.section ? ` · ${named.section}` : '';
		return tr('mcpTraffic.dumpPolicies.targetBackendRef', {
			ref: `${named?.namespace ?? 'default'}/${named?.name ?? 'backend'}${section}`
		});
	}
	if ('service' in backend) {
		const service = backend.service as {
			namespace?: string;
			hostname?: string;
			port?: number | null;
		} | null;
		return tr('mcpTraffic.dumpPolicies.targetServiceRef', {
			ref: `${service?.namespace ?? 'default'}/${service?.hostname ?? 'service'}${service?.port ? `:${service.port}` : ''}`
		});
	}
	return tr('mcpTraffic.dumpPolicies.targetBackend');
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
