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
import { useLocale } from '@/i18n';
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
	const { t } = useLocale();
	const mode = useConfigDumpMode();
	const [selectedKey, setSelectedKey] = useStickyQueryParam('policy');
	const dumpMode = mode.data?.mode === 'dump';
	const policies = (mode.data?.dump?.policies ?? []).filter(isTargetedPolicy);
	const selectedPolicy = policies.find(policy => policy.key === selectedKey);

	return (
		<div className="page-stack">
			<PageHeader
				title={t('Policies')}
				description={t('Read-only top-level policies from the active gateway dump.')}
			/>
			<ReadonlyModeBanner />

			<Panel>
				{mode.isLoading ? (
					<StatusBanner state="loading" title={t('Loading runtime policies')} />
				) : mode.error ? (
					<StatusBanner state="bad" title={t('Config dump unavailable')}>
						{mode.error.message}
					</StatusBanner>
				) : !dumpMode ? (
					<StatusBanner state="warn" title={t('Readonly policies unavailable')}>
						{t(
							'Top-level runtime policies are only available when the gateway is running from XDS config.'
						)}
					</StatusBanner>
				) : !policies.length ? (
					<EmptyState
						title={t('No top-level policies')}
						description={t('No top-level policies are present in the active gateway dump.')}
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
								title: t('Name'),
								key: 'name',
								render: (_, policy) => (
									<div className="resource-name-cell">
										<strong>{policyName(policy)}</strong>
										<small>{policy.name?.kind ?? t('Policy')}</small>
									</div>
								)
							},
							{
								title: t('Target'),
								key: 'target',
								render: (_, policy) => policyTargetLabel(policy.target)
							},
							{
								title: t('Type'),
								key: 'type',
								render: (_, policy) => <Tag>{policyTypeLabel(policy.policy)}</Tag>
							},
							{
								title: t('Inheritance'),
								key: 'inheritance',
								render: (_, policy) => policyInheritanceLabel(policy.inheritance)
							},
							{
								key: 'actions',
								onHeaderCell: () => ({ 'aria-label': t('Actions') }),
								align: 'right',
								render: (_, policy) => (
									<Tooltip content={t('View policy')}>
										<Button
											aria-label={t('View {value1}', { value1: policyName(policy) })}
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
							<span>{t('Target')}</span>
							<strong>{policyTargetLabel(selectedPolicy.target)}</strong>
						</div>
						<div>
							<span>{t('Type')}</span>
							<strong>{policyTypeLabel(selectedPolicy.policy)}</strong>
						</div>
					</div>
					<FieldLabel>{t('Policy YAML')}</FieldLabel>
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
