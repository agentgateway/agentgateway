import { Button, Table, Tag } from 'antd';
import { Eye } from 'lucide-react';

import { Drawer, EmptyState, Panel, Tooltip, YamlBlock } from '@/components/Primitives';
import { useStickyQueryParam } from '@/drawerRouteState';
import type { DumpModel, VirtualModelRouting } from '@/gateway-admin';
import { tr } from '@/i18n';
import { routeBackendLabel } from '@/pages/traffic/TrafficConfigDumpPanel';

export function DumpModelsView(props: { models: DumpModel[] }) {
	const [selectedKey, setSelectedKey] = useStickyQueryParam('model');
	const selectedModel = props.models.find(model => model.key === selectedKey);

	return (
		<>
			<Panel>
				{!props.models.length ? (
					<EmptyState
						title={tr('models.dump.emptyTitle')}
						description={tr('models.dump.emptyDescription')}
					/>
				) : (
					<div className="table-wrap">
						<Table
							size="middle"
							className="dump-models-table"
							rowKey="key"
							dataSource={props.models}
							pagination={false}
							columns={[
								{
									title: tr('models.table.name'),
									key: 'name',
									render: (_, model) => (
										<div className="resource-name-cell">
											<strong>{model.name}</strong>
											<small>{model.key}</small>
										</div>
									)
								},
								{
									title: tr('models.dump.type'),
									key: 'type',
									render: (_, model) => <Tag>{modelTypeLabel(model)}</Tag>
								},
								{
									title: tr('models.dump.visibility'),
									key: 'visibility',
									render: (_, model) => modelVisibilityLabel(model)
								},
								{
									title: tr('models.dump.target'),
									key: 'target',
									render: (_, model) => {
										const target = modelTarget(model);
										return (
											<div className="resource-name-cell">
												<strong>{target.summary}</strong>
												{target.detail ? <small>{target.detail}</small> : null}
											</div>
										);
									}
								},
								{ title: tr('models.dump.listener'), dataIndex: 'listenerKey' },
								{
									key: 'actions',
									onHeaderCell: () => ({ 'aria-label': tr('models.table.actions') }),
									align: 'right',
									render: (_, model) => (
										<Tooltip content={tr('models.dump.viewModel')}>
											<Button
												aria-label={tr('models.dump.viewModelAria', { name: model.name })}
												icon={<Eye size={16} />}
												onClick={() => setSelectedKey(model.key)}
											/>
										</Tooltip>
									)
								}
							]}
						/>
					</div>
				)}
			</Panel>

			{selectedModel ? (
				<Drawer
					title={selectedModel.name}
					headerActions={<Tag>{modelTypeLabel(selectedModel)}</Tag>}
					onClose={() => setSelectedKey(null)}
				>
					<div className="drawer-summary-list">
						<div>
							<span>{tr('models.dump.visibility')}</span>
							<strong>{modelVisibilityLabel(selectedModel)}</strong>
						</div>
						<div>
							<span>{tr('models.dump.target')}</span>
							<strong>{modelTarget(selectedModel).summary}</strong>
						</div>
						<div>
							<span>{tr('models.dump.listener')}</span>
							<strong>{selectedModel.listenerKey}</strong>
						</div>
					</div>
					<span className="field-label">{tr('models.dump.modelYaml')}</span>
					<YamlBlock value={selectedModel} />
				</Drawer>
			) : null}
		</>
	);
}

function modelTypeLabel(model: DumpModel) {
	return 'concrete' in model.kind ? tr('models.dump.typeConcrete') : tr('models.badge.virtual');
}

function modelVisibilityLabel(model: DumpModel) {
	if (!('concrete' in model.kind)) return '—';
	switch (model.kind.concrete.visibility) {
		case 'public':
			return tr('models.dump.visibilityPublic');
		case 'internal':
			return tr('models.dump.visibilityInternal');
		default:
			return model.kind.concrete.visibility;
	}
}

function modelTarget(model: DumpModel): { summary: string; detail?: string } {
	if ('concrete' in model.kind) {
		return { summary: routeBackendLabel(model.kind.concrete.backend) };
	}
	return virtualRoutingTarget(model.kind.virtual.routing);
}

function virtualRoutingTarget(routing: VirtualModelRouting): { summary: string; detail?: string } {
	if ('weighted' in routing) {
		const count = routing.weighted.length;
		return {
			summary: tr('models.virtual.summary.weighted', { count }),
			detail: routing.weighted
				.map(target =>
					target.invalid
						? tr('models.dump.weightedTargetInvalid', {
								model: target.model,
								weight: target.weight
							})
						: tr('models.dump.weightedTarget', {
								model: target.model,
								weight: target.weight
							})
				)
				.join(', ')
		};
	}
	if ('conditional' in routing) {
		const rules = routing.conditional.filter(target => target.when?.trim()).length;
		const hasFallback = routing.conditional.some(target => !target.when?.trim());
		return {
			summary: hasFallback
				? tr('models.virtual.summary.conditionalWithFallback', { count: rules })
				: tr('models.virtual.summary.conditional', { count: rules }),
			detail: routing.conditional
				.map(target =>
					target.invalid
						? tr('models.dump.conditionalTargetInvalid', { model: target.model })
						: target.model
				)
				.join(', ')
		};
	}
	if ('callout' in routing) {
		const { failureMode } = routing.callout;
		return {
			summary: tr('models.dump.callout'),
			detail:
				typeof failureMode === 'object'
					? tr('models.dump.calloutFallback', { fallback: failureMode.fallback })
					: undefined
		};
	}
	return {
		summary: tr('models.virtual.strategyOption.failover'),
		detail: routeBackendLabel(routing.failover.backend)
	};
}
