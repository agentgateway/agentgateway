import { Button, Input, Table, Tag } from 'antd';
import { Eye, Search, ShieldCheck } from 'lucide-react';
import { useMemo, useState } from 'react';

import { MultiCheckboxDropdown } from '@/components/MultiCheckboxDropdown';
import {
	Drawer,
	EmptyState,
	Field,
	PageHeader,
	Panel,
	StatusBanner,
	Tooltip,
	YamlBlock
} from '@/components/Primitives';
import { useStickyQueryParam } from '@/drawerRouteState';
import { useConfigDumpMode } from '@/hooks';
import {
	emptyPolicyFilters,
	filterPolicies,
	hasPolicyFilters,
	isTargetedPolicy,
	type PolicyFilters,
	type PolicyTargetKind,
	policyFilterOptions,
	policyInheritanceLabel,
	policyName,
	policyTargetLabel,
	policyTypeLabel,
	type TargetedPolicy
} from '@/pages/dumpPolicyUtils';
import { ReadonlyModeBanner } from '@/pages/traffic/TrafficConfigDumpPanel';

export function DumpPoliciesPage() {
	const mode = useConfigDumpMode();
	const [selectedKey, setSelectedKey] = useStickyQueryParam('policy');
	const dumpMode = mode.data?.mode === 'dump';
	const policies = useMemo(
		() => (mode.data?.dump?.policies ?? []).filter(isTargetedPolicy),
		[mode.data]
	);
	const selectedPolicy = policies.find(policy => policy.key === selectedKey);
	const [filters, setFilters] = useState<PolicyFilters>(emptyPolicyFilters);
	const filterOptions = useMemo(() => policyFilterOptions(policies), [policies]);
	const visiblePolicies = useMemo(() => filterPolicies(policies, filters), [policies, filters]);
	const filtered = hasPolicyFilters(filters);

	return (
		<div className="page-stack">
			<PageHeader
				title="Policies"
				description="Read-only top-level policies from the active gateway dump."
			/>
			<ReadonlyModeBanner />

			<Panel>
				{mode.isLoading ? (
					<StatusBanner state="loading" title="Loading runtime policies" />
				) : mode.error ? (
					<StatusBanner state="bad" title="Config dump unavailable">
						{mode.error.message}
					</StatusBanner>
				) : !dumpMode ? (
					<StatusBanner state="warn" title="Readonly policies unavailable">
						Top-level runtime policies are only available when the gateway is running from XDS
						config.
					</StatusBanner>
				) : !policies.length ? (
					<EmptyState
						title="No top-level policies"
						description="No top-level policies are present in the active gateway dump."
					/>
				) : (
					<>
						<div className="dump-policies-filter-bar">
							<Field label="Search">
								<Input
									allowClear
									size="large"
									prefix={<Search size={14} />}
									placeholder="Name, type or target"
									value={filters.search}
									onChange={event =>
										setFilters(current => ({ ...current, search: event.target.value }))
									}
								/>
							</Field>
							<MultiCheckboxDropdown
								kind="filter"
								label="Namespace"
								options={filterOptions.namespaces.map(value => ({ value, label: value }))}
								values={filters.namespaces}
								allLabel="All namespaces"
								searchLabel="Search namespaces"
								onChange={namespaces => setFilters(current => ({ ...current, namespaces }))}
							/>
							<MultiCheckboxDropdown
								kind="filter"
								label="Type"
								options={filterOptions.types.map(value => ({ value, label: value }))}
								values={filters.types}
								allLabel="All types"
								searchLabel="Search types"
								onChange={types => setFilters(current => ({ ...current, types }))}
							/>
							<MultiCheckboxDropdown
								kind="filter"
								label="Target"
								options={filterOptions.targetKinds.map(value => ({ value, label: value }))}
								values={filters.targetKinds}
								allLabel="All targets"
								onChange={targetKinds =>
									setFilters(current => ({
										...current,
										targetKinds: targetKinds as PolicyTargetKind[]
									}))
								}
							/>
							{filtered ? (
								<div className="dump-policies-filter-summary">
									<span>
										Showing {visiblePolicies.length} of {policies.length} policies
									</span>
									<Button type="link" onClick={() => setFilters(emptyPolicyFilters)}>
										Clear filters
									</Button>
								</div>
							) : null}
						</div>
						<Table<TargetedPolicy>
							rowKey="key"
							scroll={{ x: 860 }}
							locale={{
								emptyText: filtered ? 'No policies match the filters' : 'No top-level policies'
							}}
							dataSource={visiblePolicies}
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
					</>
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
