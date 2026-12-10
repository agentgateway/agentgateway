import { Button, Checkbox, Input, Table, Tag } from 'antd';
import { GitBranch, Network, Pencil, Plus, Trash2 } from 'lucide-react';
import { useMemo, useState } from 'react';

import {
	ConfigDiffDrawer,
	ConfigDiffSaveActions,
	configDiffText
} from '@/components/ConfigDiffDrawer';
import { LostFieldsWarning, useMergedEdits } from '@/components/EditorContracts';
import {
	Drawer,
	Dropdown,
	EmptyState,
	Field,
	PageHeader,
	Panel,
	StatusBanner,
	Tooltip
} from '@/components/Primitives';
import { contentKeys } from '@/contentKeys';
import { useStickyQueryParam } from '@/drawerRouteState';
import type {
	LocalAttachedRoute,
	LocalAttachedTCPRoute,
	LocalTLSServerConfig
} from '@/gateway-config';
import {
	resetFinishedSaves,
	useConfigResourcesByKind,
	useDeleteConfigResource,
	useLoadedRow,
	useRawGatewayConfig,
	useRuntimeInfo,
	useUpdateConfig,
	useUpsertConfigResource
} from '@/hooks';
import { tr } from '@/i18n';
import { TrafficPolicySection } from '@/pages/traffic/TrafficPolicySection';
import { type SchemaHelp, useSchemaHelp } from '@/schemaHelp';
import { trafficGatewayMap } from '@/traffic';
import type {
	GatewayConfig,
	TrafficBind,
	TrafficGateway,
	TrafficGatewayListener,
	TrafficListener,
	TrafficRoute,
	TrafficTcpRoute
} from '@/types';

type GatewayRow = {
	name: string;
	gateway: TrafficGateway;
};

type GatewayEditorState = {
	previousName?: string;
	name: string;
	gateway: TrafficGateway;
};

type GatewayListenerEditorState = {
	gatewayName: string;
	listenerIndex?: number;
	listener: TrafficGatewayListener;
};

type GatewayProtocol = 'HTTP' | 'HTTPS' | 'TCP' | 'TLS';

const gatewayProtocolOptions = [
	{ value: 'HTTP', label: 'HTTP' },
	{ value: 'HTTPS', label: 'HTTPS' },
	{ value: 'TCP', label: 'TCP' },
	{ value: 'TLS', label: 'TLS' }
];

export function TrafficGatewaysPage() {
	const runtime = useRuntimeInfo();
	const hybrid = runtime.data?.ui.configStoreMode === 'hybrid';
	const gatewayQuery = useConfigResourcesByKind('traffic.gateway');
	const update = useUpdateConfig();
	const upsertResource = useUpsertConfigResource();
	const deleteResource = useDeleteConfigResource();
	const help = useSchemaHelp();
	const [drawer, setDrawer] = useStickyQueryParam('gateway');
	const [migrationOpen, setMigrationOpen] = useState(false);
	const gatewayMap = useMemo(
		() => trafficGatewayMap(gatewayQuery.data?.resources),
		[gatewayQuery.data]
	);
	const gateways = useMemo<GatewayRow[]>(
		() => Object.entries(gatewayMap).map(([name, gateway]) => ({ name, gateway })),
		[gatewayMap]
	);
	const hasLegacyBinds = Boolean(runtime.data?.config?.binds);
	const defaultTraffic = defaultGatewayTraffic(runtime.data?.config);
	const activeGateway =
		drawer === 'new'
			? { name: availableGatewayName(gatewayMap, undefined), gateway: { port: 8080 } }
			: drawer && !drawer.startsWith('listener:')
				? gatewayEditorFromName(drawer, gatewayMap)
				: null;
	const activeListener = gatewayListenerEditorFromValue(drawer, gatewayMap);
	const drawerGateway = activeGateway?.previousName ?? activeListener?.gatewayName;
	const drawerFileDiff =
		Boolean(activeGateway || activeListener) &&
		!(hybrid && (!drawerGateway || databaseGateway(drawerGateway)));
	const rawConfig = useRawGatewayConfig({ enabled: hasLegacyBinds || drawerFileDiff });
	const migration = useMemo(() => bindMigration(rawConfig.data), [rawConfig.data]);
	const showLegacyBindsWarning = hasLegacyBinds && gateways.length === 0;
	const isLoading = runtime.isLoading || gatewayQuery.isLoading;
	const error = runtime.error ?? gatewayQuery.error ?? rawConfig.error;

	const editingRow = useLoadedRow(
		gatewayQuery.data?.resources,
		'traffic.gateway',
		activeGateway?.previousName ?? activeListener?.gatewayName
	);

	function closeDrawer() {
		setDrawer(null, 'replace');
	}

	function cancelDrawer() {
		resetFinishedSaves(update, upsertResource);
		closeDrawer();
	}

	function saveGateway(draft: GatewayEditorState) {
		upsertResource.mutate(
			{
				kind: 'traffic.gateway',
				value: { name: draft.name, ...cleanGateway(draft.gateway) },
				previousId: draft.previousName,
				row: editingRow
			},
			{ onSuccess: closeDrawer }
		);
	}

	function deleteGateway(name: string) {
		deleteResource.mutate({ kind: 'traffic.gateway', id: name });
	}

	function databaseGateway(name: string) {
		return gatewayQuery.data?.resources.some(
			resource => resource.id === name && resource.source === 'database'
		);
	}

	function saveGatewayListeners(
		gatewayName: string,
		updateListeners: (gateway: TrafficGateway) => void
	) {
		const gateway = structuredClone(gatewayMap[gatewayName]);
		if (!gateway) return;
		updateListeners(gateway);
		upsertResource.mutate(
			{
				kind: 'traffic.gateway',
				value: { name: gatewayName, ...cleanGateway(gateway) },
				previousId: gatewayName,
				// Row actions save without opening a drawer.
				row: editingRow?.id === gatewayName ? editingRow : undefined
			},
			{ onSuccess: closeDrawer }
		);
	}

	const saving = update.isPending || upsertResource.isPending || deleteResource.isPending;
	const saveError =
		update.error?.message ?? upsertResource.error?.message ?? deleteResource.error?.message ?? null;
	const drawerError = update.error?.message ?? upsertResource.error?.message;
	const saved = update.isSuccess || upsertResource.isSuccess || deleteResource.isSuccess;

	return (
		<div className="page-stack">
			<PageHeader
				title={tr('mcpTraffic.gateways.title')}
				description={tr('mcpTraffic.gateways.description')}
				actions={
					<Button type="primary" icon={<Plus size={16} />} onClick={() => setDrawer('new')}>
						{tr('mcpTraffic.gateways.addGateway')}
					</Button>
				}
			/>

			{saveError && !activeGateway && !activeListener ? (
				<StatusBanner state="bad" title={tr('common.saveFailed')}>
					{saveError}
				</StatusBanner>
			) : null}
			{saved ? (
				<StatusBanner state="ok" title={tr('mcpTraffic.shared.configurationSaved')} />
			) : null}
			{showLegacyBindsWarning ? (
				<StatusBanner
					state="warn"
					title={tr('mcpTraffic.gateways.legacyBindsTitle')}
					action={
						migration ? (
							<Button icon={<GitBranch size={16} />} onClick={() => setMigrationOpen(true)}>
								{tr('mcpTraffic.gateways.reviewMigration')}
							</Button>
						) : null
					}
				>
					{renderInlineCode(tr('mcpTraffic.gateways.legacyBindsDescription'))}
				</StatusBanner>
			) : null}

			<Panel>
				{isLoading ? (
					<StatusBanner state="loading" title={tr('mcpTraffic.gateways.loading')} />
				) : error ? (
					<StatusBanner state="bad" title={tr('mcpTraffic.shared.configurationApiUnavailable')}>
						{error.message}
					</StatusBanner>
				) : gatewayQuery.forbidden ? (
					<StatusBanner state="warn" title={tr('mcpTraffic.gateways.hiddenTitle')}>
						{tr('mcpTraffic.gateways.hiddenDescription')}
					</StatusBanner>
				) : gateways.length === 0 ? (
					<EmptyState
						title={tr('mcpTraffic.gateways.emptyTitle')}
						description={tr('mcpTraffic.gateways.emptyDescription')}
						action={
							<Button type="primary" icon={<Network size={16} />} onClick={() => setDrawer('new')}>
								{tr('mcpTraffic.gateways.addGateway')}
							</Button>
						}
					/>
				) : (
					<div className="traffic-bind-list">
						{gateways.map(({ name, gateway }) => (
							<section className="traffic-bind" key={name}>
								<div className="traffic-bind-header">
									<div>
										<h3>{name}</h3>
										<p>{gatewaySummary(gateway)}</p>
									</div>
									<div className="button-row">
										<Tag>{gatewayProtocolLabel(gateway)}</Tag>
										<Tag color={gatewayHasTls(gateway) ? 'success' : undefined}>
											{gatewayHasTls(gateway)
												? tr('mcpTraffic.shared.tls')
												: tr('mcpTraffic.shared.plain')}
										</Tag>
										{gateway.listeners?.length ? (
											<Tooltip content={tr('mcpTraffic.shared.addListener')}>
												<Button
													aria-label={tr('mcpTraffic.shared.addListener')}
													icon={<Plus size={16} />}
													disabled={hybrid && !databaseGateway(name)}
													onClick={() => setDrawer(`listener:new:${name}`)}
												/>
											</Tooltip>
										) : null}
										<Tooltip
											content={
												hybrid && !databaseGateway(name)
													? tr('mcpTraffic.gateways.fileOwnedEditDisabled')
													: tr('mcpTraffic.gateways.editGateway')
											}
										>
											<Button
												aria-label={tr('mcpTraffic.gateways.editGateway')}
												icon={<Pencil size={16} />}
												disabled={hybrid && !databaseGateway(name)}
												onClick={() => setDrawer(name)}
											/>
										</Tooltip>
										<Tooltip
											content={
												hybrid && !databaseGateway(name)
													? tr('mcpTraffic.gateways.fileOwnedDeleteDisabled')
													: tr('mcpTraffic.gateways.deleteGateway')
											}
										>
											<Button
												danger
												aria-label={tr('mcpTraffic.gateways.deleteGateway')}
												icon={<Trash2 size={16} />}
												disabled={hybrid && !databaseGateway(name)}
												onClick={() => deleteGateway(name)}
											/>
										</Tooltip>
									</div>
								</div>
								{gateway.listeners?.length ? (
									<Table<TrafficGatewayListener>
										size="middle"
										rowKey={listener => gateway.listeners?.indexOf(listener) ?? 0}
										dataSource={gateway.listeners}
										pagination={false}
										columns={[
											{
												title: tr('mcpTraffic.shared.name'),
												key: 'name',
												render: (_, listener, listenerIndex) => (
													<strong>{gatewayListenerName(listener, listenerIndex)}</strong>
												)
											},
											{
												title: tr('mcpTraffic.shared.hostname'),
												key: 'hostname',
												render: (_, listener) => listener.hostname || '*'
											},
											{
												title: tr('mcpTraffic.shared.protocol'),
												key: 'protocol',
												render: (_, listener) => gatewayProtocolLabel(listener)
											},
											{
												title: tr('mcpTraffic.shared.tls'),
												key: 'tls',
												render: (_, listener) => (
													<Tag color={listener.tls ? 'success' : undefined}>
														{listener.tls
															? tr('mcpTraffic.shared.tls')
															: tr('mcpTraffic.shared.plain')}
													</Tag>
												)
											},
											{
												title: tr('nav.policies'),
												key: 'policies',
												render: (_, listener) => gatewayListenerPolicyCount(listener)
											},
											{
												key: 'actions',
												align: 'right',
												render: (_, _listener, listenerIndex) => (
													<div className="row-actions">
														<Tooltip
															content={
																hybrid && !databaseGateway(name)
																	? tr('mcpTraffic.gateways.fileOwnedListenerEditDisabled')
																	: tr('mcpTraffic.shared.editListener')
															}
														>
															<Button
																aria-label={tr('mcpTraffic.shared.editListener')}
																icon={<Pencil size={16} />}
																disabled={hybrid && !databaseGateway(name)}
																onClick={() => setDrawer(`listener:edit:${name}:${listenerIndex}`)}
															/>
														</Tooltip>
														<Tooltip
															content={
																hybrid && !databaseGateway(name)
																	? tr('mcpTraffic.gateways.fileOwnedListenerDeleteDisabled')
																	: tr('mcpTraffic.shared.deleteListener')
															}
														>
															<Button
																danger
																aria-label={tr('mcpTraffic.shared.deleteListener')}
																icon={<Trash2 size={16} />}
																disabled={hybrid && !databaseGateway(name)}
																onClick={() =>
																	saveGatewayListeners(name, gateway => {
																		if (!gateway.listeners) return;
																		gateway.listeners = gateway.listeners.filter(
																			(_, index) => index !== listenerIndex
																		);
																		if (gateway.listeners.length === 0) delete gateway.listeners;
																	})
																}
															/>
														</Tooltip>
													</div>
												)
											}
										]}
									/>
								) : null}
							</section>
						))}
					</div>
				)}
			</Panel>

			{activeGateway ? (
				<GatewayEditor
					key={`${activeGateway.previousName ?? 'new'}:${drawer ?? ''}`}
					initial={activeGateway}
					config={rawConfig.data}
					gateways={gatewayMap}
					defaultTraffic={defaultTraffic}
					help={help}
					saving={saving}
					databaseBacked={
						hybrid && (!activeGateway.previousName || databaseGateway(activeGateway.previousName))
					}
					saveError={drawerError}
					onCancel={cancelDrawer}
					onSave={saveGateway}
				/>
			) : null}

			{activeListener ? (
				<GatewayListenerEditor
					key={drawer ?? 'listener-local'}
					editing={activeListener}
					config={rawConfig.data}
					gateways={gatewayMap}
					help={help}
					saving={saving}
					databaseBacked={hybrid && databaseGateway(activeListener.gatewayName)}
					saveError={drawerError}
					onCancel={cancelDrawer}
					onSave={(gatewayName, listener, listenerIndex) =>
						saveGatewayListeners(gatewayName, gateway => {
							gateway.listeners ??= [];
							if (typeof listenerIndex === 'number') {
								gateway.listeners[listenerIndex] = listener;
							} else {
								gateway.listeners.push(listener);
							}
						})
					}
				/>
			) : null}

			{migrationOpen && rawConfig.data && migration ? (
				<ConfigDiffDrawer
					title={tr('mcpTraffic.gateways.migrateTitle')}
					{...configDiffText(rawConfig.data, migration.config)}
					saving={update.isPending}
					onClose={() => setMigrationOpen(false)}
					onSave={() =>
						update.mutate(
							next => {
								applyBindMigration(next);
							},
							{
								onSuccess: () => setMigrationOpen(false)
							}
						)
					}
				/>
			) : null}
		</div>
	);
}

function GatewayEditor(props: {
	initial: GatewayEditorState;
	config?: GatewayConfig;
	gateways: Record<string, TrafficGateway>;
	defaultTraffic: string[];
	help: SchemaHelp;
	saving: boolean;
	databaseBacked?: boolean;
	saveError?: string;
	onCancel: () => void;
	onSave: (draft: GatewayEditorState) => void;
}) {
	const [name, setName] = useState(props.initial.name);
	const [defaultGateway, setDefaultGateway] = useState(props.initial.name === 'default');
	const [gateway, setGateway] = useState<TrafficGateway>(structuredClone(props.initial.gateway));
	const [multipleListeners, setMultipleListeners] = useState(Boolean(gateway.listeners?.length));
	const [cert, setCert] = useState(gateway.tls?.cert ?? '');
	const [key, setKey] = useState(gateway.tls?.key ?? '');
	const policyCount = gatewayPolicyCount(gateway);
	const protocol = effectiveGatewayProtocol(gateway);
	const hasTls = protocol === 'HTTPS' || protocol === 'TLS';
	const canEnableMultipleListeners = protocol === 'HTTP' && policyCount === 0;
	const anotherDefaultGateway = Boolean(
		props.gateways.default && props.initial.previousName !== 'default'
	);
	const invalidDefaultName = !defaultGateway && name.trim() === 'default';
	const duplicateName = Boolean(
		name.trim() && name.trim() !== props.initial.previousName && props.gateways[name.trim()]
	);
	const preview: TrafficGateway = {
		...(multipleListeners ? withoutGatewayPolicies(gateway) : gateway),
		listeners: multipleListeners
			? gateway.listeners?.length
				? gateway.listeners
				: [{ name: 'listener1' }]
			: [],
		tls:
			!multipleListeners &&
			(protocol === 'HTTPS' || protocol === 'TLS') &&
			(cert.trim() || key.trim())
				? { ...(gateway.tls ?? {}), cert: cert.trim(), key: key.trim() }
				: null
	};
	const merged = useMergedEdits(
		props.initial.previousName ? props.initial.gateway : undefined,
		preview,
		['$defs', 'LocalGateway']
	);
	// Normalize after merging so fields this cleanup drops still count as edited.
	// TLS without cert/key (e.g. SPIFFE) shows as `tls: null` either way, so the
	// merge keeps it; drop it when the gateway no longer allows TLS.
	const saved = cleanGateway(
		!multipleListeners && hasTls ? merged.value : { ...merged.value, tls: null }
	);

	return (
		<Drawer
			title={
				props.initial.previousName
					? tr('mcpTraffic.gateways.editGateway')
					: tr('mcpTraffic.gateways.addGateway')
			}
			onClose={props.onCancel}
			error={props.saveError}
			raw={{
				schemaPath: ['$defs', 'LocalGateway'],
				value: () => saved,
				onChange: value => {
					const next = value as TrafficGateway;
					setGateway(next);
					setMultipleListeners(Boolean(next.listeners?.length));
					setCert(next.tls?.cert ?? '');
					setKey(next.tls?.key ?? '');
					merged.reset(next);
				}
			}}
			footer={
				<ConfigDiffSaveActions
					config={props.config}
					resourceDiff={
						props.databaseBacked
							? {
									original: {
										name: props.initial.name,
										...props.initial.gateway
									},
									modified: { name: name.trim(), ...saved }
								}
							: undefined
					}
					diffTitle={tr('mcpTraffic.gateways.diffTitle')}
					saveLabel={tr('mcpTraffic.gateways.saveGateway')}
					saving={props.saving}
					saveDisabled={invalidDefaultName || duplicateName}
					onCancel={props.onCancel}
					onSave={() =>
						props.onSave({
							previousName: props.initial.previousName,
							name: name.trim(),
							gateway: saved
						})
					}
					applyDiff={next => {
						next.gateways ??= {};
						if (props.initial.previousName && props.initial.previousName !== name.trim()) {
							delete next.gateways[props.initial.previousName];
						}
						next.gateways[name.trim()] = saved;
					}}
				/>
			}
		>
			<LostFieldsWarning lost={merged.lost} />
			<div className="form-grid gateway-identity-grid">
				<Field
					label={tr('mcpTraffic.shared.name')}
					missing={!name.trim()}
					tooltip={tr('mcpTraffic.gateways.nameTooltip')}
				>
					<Input
						value={name}
						disabled={defaultGateway}
						onChange={event => setName(event.target.value)}
						placeholder="public"
					/>
				</Field>
				<Field
					label={tr('mcpTraffic.shared.port')}
					path="port"
					tooltip={props.help.field<TrafficGateway>('LocalGateway', 'port')}
				>
					<Input
						value={gateway.port?.toString() ?? ''}
						onChange={event =>
							setGateway({
								...gateway,
								port: parsePort(event.target.value)
							})
						}
						placeholder="443"
					/>
				</Field>
			</div>

			<div className="gateway-default-option">
				<Checkbox
					className="config-option-row"
					checked={defaultGateway}
					disabled={anotherDefaultGateway}
					onChange={event => {
						const checked = event.target.checked;
						setDefaultGateway(checked);
						setName(
							checked ? 'default' : availableGatewayName(props.gateways, props.initial.previousName)
						);
					}}
				>
					<strong>{tr('mcpTraffic.gateways.defaultGateway')}</strong>
					<small>
						{anotherDefaultGateway
							? tr('mcpTraffic.gateways.defaultGatewayTaken')
							: tr('mcpTraffic.gateways.defaultGatewayDescription')}
					</small>
				</Checkbox>

				{invalidDefaultName ? (
					<StatusBanner state="bad" title={tr('mcpTraffic.gateways.defaultNameReservedTitle')}>
						{renderInlineCode(tr('mcpTraffic.gateways.defaultNameReservedDescription'))}
					</StatusBanner>
				) : duplicateName ? (
					<StatusBanner state="bad" title={tr('mcpTraffic.gateways.duplicateNameTitle')}>
						{tr('mcpTraffic.gateways.duplicateNameDescription')}
					</StatusBanner>
				) : null}

				{defaultGateway && props.initial.previousName !== 'default' ? (
					<StatusBanner state="warn" title={tr('mcpTraffic.gateways.defaultGateway')}>
						{props.defaultTraffic.length
							? tr('mcpTraffic.gateways.defaultGatewayImpact', {
									traffic: props.defaultTraffic.join(tr('mcpTraffic.gateways.trafficListSeparator'))
								})
							: tr('mcpTraffic.gateways.defaultGatewayNoImpact')}
					</StatusBanner>
				) : null}
			</div>

			{!multipleListeners ? (
				<div className="form-grid">
					<Field
						label={tr('mcpTraffic.shared.protocol')}
						path="protocol"
						tooltip={props.help.field<TrafficGateway>('LocalGateway', 'protocol')}
					>
						<Dropdown
							ariaLabel={tr('mcpTraffic.shared.protocol')}
							value={protocol}
							options={gatewayProtocolOptions}
							onChange={value => {
								const nextProtocol = value as GatewayProtocol;
								setGateway({
									...gateway,
									protocol: nextProtocol,
									tls: nextProtocol === 'HTTPS' || nextProtocol === 'TLS' ? gateway.tls : null
								});
								if (nextProtocol === 'HTTP' || nextProtocol === 'TCP') {
									setCert('');
									setKey('');
								}
							}}
						/>
					</Field>
				</div>
			) : null}

			<div className="form-grid">
				<Checkbox
					className="config-option-row"
					checked={multipleListeners}
					disabled={!multipleListeners && !canEnableMultipleListeners}
					onChange={event => {
						const enabled = event.target.checked;
						setMultipleListeners(enabled);
						if (enabled) {
							setGateway(current => ({
								...withoutGatewayPolicies(current),
								protocol: null,
								tls: null,
								listeners: current.listeners?.length ? current.listeners : [{ name: 'listener1' }]
							}));
							setCert('');
							setKey('');
						} else {
							setGateway(current => ({ ...current, listeners: [] }));
						}
					}}
				>
					<strong>{tr('mcpTraffic.gateways.multipleListeners')}</strong>
					<small>
						{!multipleListeners && !canEnableMultipleListeners
							? tr('mcpTraffic.gateways.multipleListenersDisabled')
							: tr('mcpTraffic.gateways.multipleListenersDescription')}
					</small>
				</Checkbox>
			</div>

			{!multipleListeners ? (
				protocol === 'HTTPS' || protocol === 'TLS' ? (
					<GatewayTLSFields
						cert={cert}
						keyValue={key}
						help={props.help}
						onCertChange={setCert}
						onKeyChange={setKey}
					/>
				) : null
			) : null}

			{!multipleListeners ? (
				<TrafficPolicySection
					title={tr('mcpTraffic.gateways.gatewayPolicies')}
					schemaRoot="LocalGatewayPolicy"
					policies={gatewayPolicies(gateway)}
					onChange={policies => setGateway({ ...withoutGatewayPolicies(gateway), ...policies })}
				/>
			) : null}
		</Drawer>
	);
}

function defaultGatewayTraffic(config: { llm: boolean; mcp: boolean; ui: boolean } | undefined) {
	const traffic: string[] = [];
	if (config?.llm) traffic.push('LLM');
	if (config?.ui) traffic.push('UI');
	if (config?.mcp) traffic.push('MCP');
	return traffic;
}

function availableGatewayName(
	gateways: Record<string, TrafficGateway> | undefined,
	currentName: string | undefined
) {
	const names = new Set(Object.keys(gateways ?? {}));
	if (currentName) names.delete(currentName);
	if (!names.has('public')) return 'public';
	let suffix = 2;
	while (names.has(`public-${suffix}`)) suffix += 1;
	return `public-${suffix}`;
}

function GatewayTLSFields(props: {
	cert: string;
	keyValue: string;
	help: SchemaHelp;
	onCertChange: (value: string) => void;
	onKeyChange: (value: string) => void;
}) {
	return (
		<details>
			<summary>{tr('mcpTraffic.shared.tls')}</summary>
			<div className="form-grid">
				<Field
					label={tr('mcpTraffic.shared.certificate')}
					path="tls.cert"
					tooltip={props.help.field<LocalTLSServerConfig>('LocalTLSServerConfig', 'cert')}
				>
					<Input
						value={props.cert}
						onChange={event => props.onCertChange(event.target.value)}
						placeholder="/etc/certs/tls.crt"
					/>
				</Field>
				<Field
					label={tr('mcpTraffic.shared.key')}
					path="tls.key"
					tooltip={props.help.field<LocalTLSServerConfig>('LocalTLSServerConfig', 'key')}
				>
					<Input
						value={props.keyValue}
						onChange={event => props.onKeyChange(event.target.value)}
						placeholder="/etc/certs/tls.key"
					/>
				</Field>
			</div>
		</details>
	);
}

function GatewayListenerEditor(props: {
	editing: GatewayListenerEditorState;
	config?: GatewayConfig;
	gateways: Record<string, TrafficGateway>;
	help: SchemaHelp;
	saving: boolean;
	databaseBacked?: boolean;
	saveError?: string;
	onCancel: () => void;
	onSave: (gatewayName: string, listener: TrafficGatewayListener, listenerIndex?: number) => void;
}) {
	const [listener, setListener] = useState<TrafficGatewayListener>(
		structuredClone(props.editing.listener)
	);
	const [cert, setCert] = useState(listener.tls?.cert ?? '');
	const [key, setKey] = useState(listener.tls?.key ?? '');
	const protocol = effectiveGatewayProtocol(listener);
	const preview: TrafficGatewayListener = {
		...listener,
		tls:
			(protocol === 'HTTPS' || protocol === 'TLS') && (cert.trim() || key.trim())
				? { ...(listener.tls ?? {}), cert: cert.trim(), key: key.trim() }
				: null
	};
	const merged = useMergedEdits(
		typeof props.editing.listenerIndex === 'number' ? props.editing.listener : undefined,
		preview,
		['$defs', 'LocalGatewayListener']
	);
	// Normalize after merging so fields this cleanup drops still count as edited.
	// See GatewayEditor for why TLS is dropped here.
	const saved = cleanGatewayListener(
		protocol === 'HTTPS' || protocol === 'TLS' ? merged.value : { ...merged.value, tls: null }
	);
	const originalGateway = props.gateways[props.editing.gatewayName];
	const modifiedGateway = originalGateway ? structuredClone(originalGateway) : undefined;
	if (modifiedGateway) {
		modifiedGateway.listeners ??= [];
		if (typeof props.editing.listenerIndex === 'number') {
			modifiedGateway.listeners[props.editing.listenerIndex] = saved;
		} else {
			modifiedGateway.listeners.push(saved);
		}
	}

	return (
		<Drawer
			title={
				typeof props.editing.listenerIndex === 'number'
					? tr('mcpTraffic.shared.editListener')
					: tr('mcpTraffic.shared.addListener')
			}
			onClose={props.onCancel}
			error={props.saveError}
			raw={{
				schemaPath: ['$defs', 'LocalGatewayListener'],
				value: () => saved,
				onChange: value => {
					const next = value as TrafficGatewayListener;
					setListener(next);
					setCert(next.tls?.cert ?? '');
					setKey(next.tls?.key ?? '');
					merged.reset(next);
				}
			}}
			footer={
				<ConfigDiffSaveActions
					config={props.config}
					resourceDiff={
						props.databaseBacked && originalGateway && modifiedGateway
							? {
									original: {
										name: props.editing.gatewayName,
										...originalGateway
									},
									modified: {
										name: props.editing.gatewayName,
										...modifiedGateway
									}
								}
							: undefined
					}
					diffTitle={tr('mcpTraffic.gateways.listenerDiffTitle')}
					saveLabel={tr('mcpTraffic.shared.saveListener')}
					saving={props.saving}
					onCancel={props.onCancel}
					onSave={() => props.onSave(props.editing.gatewayName, saved, props.editing.listenerIndex)}
					applyDiff={next => {
						const gateway = next.gateways?.[props.editing.gatewayName];
						if (!gateway) return;
						gateway.listeners ??= [];
						if (typeof props.editing.listenerIndex === 'number') {
							gateway.listeners[props.editing.listenerIndex] = saved;
						} else {
							gateway.listeners.push(saved);
						}
					}}
				/>
			}
		>
			<LostFieldsWarning lost={merged.lost} />
			<div className="form-grid">
				<Field
					label={tr('mcpTraffic.shared.name')}
					path="name"
					tooltip={props.help.field<TrafficGatewayListener>('LocalGatewayListener', 'name')}
				>
					<Input
						value={listener.name ?? ''}
						onChange={event => setListener({ ...listener, name: event.target.value || null })}
						placeholder="listener1"
					/>
				</Field>
				<Field
					label={tr('mcpTraffic.shared.protocol')}
					path="protocol"
					tooltip={props.help.field<TrafficGatewayListener>('LocalGatewayListener', 'protocol')}
				>
					<Dropdown
						ariaLabel={tr('mcpTraffic.shared.protocol')}
						value={protocol}
						options={gatewayProtocolOptions}
						onChange={value => {
							const nextProtocol = value as GatewayProtocol;
							setListener({
								...listener,
								protocol: nextProtocol,
								tls: nextProtocol === 'HTTPS' || nextProtocol === 'TLS' ? listener.tls : null
							});
							if (nextProtocol === 'HTTP' || nextProtocol === 'TCP') {
								setCert('');
								setKey('');
							}
						}}
					/>
				</Field>
				<Field
					label={tr('mcpTraffic.shared.hostname')}
					path="hostname"
					tooltip={props.help.field<TrafficGatewayListener>(
						'LocalGatewayListener',
						'hostname',
						tr('mcpTraffic.shared.hostnameTooltip')
					)}
				>
					<Input
						value={listener.hostname ?? ''}
						onChange={event => setListener({ ...listener, hostname: event.target.value || null })}
						placeholder="*"
					/>
				</Field>
			</div>
			{protocol === 'HTTPS' || protocol === 'TLS' ? (
				<GatewayTLSFields
					cert={cert}
					keyValue={key}
					help={props.help}
					onCertChange={setCert}
					onKeyChange={setKey}
				/>
			) : null}
			<TrafficPolicySection
				title={tr('mcpTraffic.shared.listenerPolicies')}
				schemaRoot="LocalGatewayPolicy"
				policies={gatewayListenerPolicies(listener)}
				onChange={policies =>
					setListener({
						...withoutGatewayListenerPolicies(listener),
						...policies
					})
				}
			/>
		</Drawer>
	);
}

function gatewayEditorFromName(
	name: string,
	gateways: Record<string, TrafficGateway> | undefined
): GatewayEditorState | null {
	const gateway = gateways?.[name];
	return gateway ? { previousName: name, name, gateway: structuredClone(gateway) } : null;
}

function gatewayListenerEditorFromValue(
	value: string | null,
	gateways: Record<string, TrafficGateway> | undefined
): GatewayListenerEditorState | null {
	if (!value?.startsWith('listener:')) return null;
	const parts = value.split(':');
	const [, action, gatewayName, index] = parts;
	const gateway = gateways?.[gatewayName];
	if (!gateway) return null;
	if (action === 'new' && parts.length === 3) {
		return {
			gatewayName,
			listener: {
				name: `listener${(gateway.listeners?.length ?? 0) + 1}`
			}
		};
	}
	if (action !== 'edit' || parts.length !== 4) return null;
	const listenerIndex = Number(index);
	if (!Number.isInteger(listenerIndex)) return null;
	const listener = gateway.listeners?.[listenerIndex];
	return listener
		? {
				gatewayName,
				listenerIndex,
				listener: structuredClone(listener)
			}
		: null;
}

function parsePort(value: string) {
	const parsed = Number(value);
	return Number.isInteger(parsed) && parsed > 0 ? parsed : null;
}

function cleanGateway(gateway: TrafficGateway): TrafficGateway {
	const next = { ...gateway };
	if (next.listeners?.length) {
		next.listeners = next.listeners.map(cleanGatewayListener);
	} else {
		delete next.listeners;
	}
	if (!next.port) delete next.port;
	if (!next.tls) delete next.tls;
	cleanProtocol(next);
	return Object.fromEntries(
		Object.entries(next).filter(([, value]) => value !== null && value !== undefined)
	) as TrafficGateway;
}

function cleanGatewayListener(listener: TrafficGatewayListener): TrafficGatewayListener {
	const { port: _port, ...next } = listener as TrafficGatewayListener & {
		port?: number | null;
	};
	cleanProtocol(next);
	return Object.fromEntries(
		Object.entries(next).filter(([, value]) => value !== null && value !== undefined)
	) as TrafficGatewayListener;
}

function cleanProtocol(
	value: (TrafficGateway | TrafficGatewayListener) & {
		protocol?: GatewayProtocol | null;
	}
) {
	if (value.protocol === 'HTTP' && !value.tls) delete value.protocol;
	if (value.protocol === 'HTTPS' && value.tls) delete value.protocol;
}

function effectiveGatewayProtocol(
	value: (TrafficGateway | TrafficGatewayListener) & {
		protocol?: GatewayProtocol | null;
	}
): GatewayProtocol {
	return value.protocol ?? (value.tls ? 'HTTPS' : 'HTTP');
}

function bindMigration(config: GatewayConfig | null | undefined) {
	if (!config?.binds?.length) return null;
	const next = structuredClone(config);
	const convertedListeners = applyBindMigration(next);
	return convertedListeners > 0 ? { config: next, convertedListeners } : null;
}

function applyBindMigration(config: GatewayConfig) {
	if (!config.binds?.length) return 0;
	config.gateways ??= {};
	const remainingBinds: TrafficBind[] = [];
	let convertedListeners = 0;
	const migratableBinds = config.binds.filter(bind => {
		if (!bindIsMigratable(bind)) return false;
		const convertible = bind.listeners.filter(listenerIsMigratable);
		return (
			convertible.length > 0 &&
			convertible.length === bind.listeners.length &&
			hasOneRouteKind(convertible) &&
			!hasMixedTls(convertible)
		);
	});
	const useDefaultGateway = migratableBinds.length === 1 && !config.gateways.default;

	for (const bind of config.binds) {
		if (!bindIsMigratable(bind)) {
			remainingBinds.push(bind);
			continue;
		}
		const convertible = bind.listeners.filter(listenerIsMigratable);
		if (
			!convertible.length ||
			convertible.length !== bind.listeners.length ||
			!hasOneRouteKind(convertible) ||
			hasMixedTls(convertible)
		) {
			remainingBinds.push(bind);
			continue;
		}

		const gatewayName = useDefaultGateway
			? 'default'
			: uniqueGatewayName(config.gateways, `port-${bind.port}`);
		const listenerlessGateway = convertible.length === 1 && useDefaultGateway;
		const gateway: TrafficGateway = listenerlessGateway
			? migratedSingleListenerGateway(convertible[0], bind.port)
			: {
					port: bind.port,
					listeners: convertible.map((listener, listenerIndex) =>
						migratedGatewayListener(listener, listenerIndex)
					)
				};
		config.gateways[gatewayName] = cleanGateway(gateway);

		const migratedRoutes = convertible.flatMap((listener, listenerIndex) =>
			(listener.routes ?? []).map(route =>
				migratedRoute(
					route,
					convertedRouteGatewayRef(
						gatewayName,
						listener,
						listenerIndex,
						listenerlessGateway,
						useDefaultGateway
					)
				)
			)
		);
		if (migratedRoutes.length) {
			config.routes = [...(config.routes ?? []), ...migratedRoutes];
		}
		const migratedTcpRoutes = convertible.flatMap((listener, listenerIndex) =>
			(listener.tcpRoutes ?? []).map(route =>
				migratedTcpRoute(
					route,
					convertedRouteGatewayRef(
						gatewayName,
						listener,
						listenerIndex,
						listenerlessGateway,
						useDefaultGateway
					)
				)
			)
		);
		if (migratedTcpRoutes.length) {
			config.tcpRoutes = [...(config.tcpRoutes ?? []), ...migratedTcpRoutes];
		}

		convertedListeners += convertible.length;
	}

	if (remainingBinds.length) config.binds = remainingBinds;
	else delete config.binds;
	if (config.routes?.length === 0) delete config.routes;
	if (config.tcpRoutes?.length === 0) delete config.tcpRoutes;
	return convertedListeners;
}

function bindIsMigratable(bind: TrafficBind) {
	return (
		Boolean(bind.port) &&
		(!bind.mode || bind.mode === 'standard') &&
		(!bind.tunnelProtocol || bind.tunnelProtocol === 'direct') &&
		Array.isArray(bind.listeners)
	);
}

function listenerIsMigratable(listener: TrafficListener) {
	const protocol = listener.protocol ?? 'HTTP';
	if (protocol === 'HTTP' || protocol === 'HTTPS') {
		return (protocol === 'HTTP' || Boolean(listener.tls)) && Array.isArray(listener.routes);
	}
	return (protocol === 'TCP' || protocol === 'TLS') && Array.isArray(listener.tcpRoutes);
}

function hasOneRouteKind(listeners: TrafficListener[]) {
	const first = legacyListenerRouteKind(listeners[0]);
	return listeners.every(listener => legacyListenerRouteKind(listener) === first);
}

function hasMixedTls(listeners: TrafficListener[]) {
	const first = legacyListenerUsesTls(listeners[0]);
	return listeners.some(listener => legacyListenerUsesTls(listener) !== first);
}

function legacyListenerRouteKind(listener: TrafficListener) {
	return listener.protocol === 'TCP' || listener.protocol === 'TLS' ? 'tcp' : 'http';
}

function legacyListenerUsesTls(listener: TrafficListener | undefined) {
	return listener?.protocol === 'HTTPS' || listener?.protocol === 'TLS';
}

function migratedGatewayListener(
	listener: TrafficListener,
	listenerIndex: number
): TrafficGatewayListener {
	const { routes: _routes, tcpRoutes: _tcpRoutes, protocol, ...rest } = listener;
	const policies = rest.policies && typeof rest.policies === 'object' ? rest.policies : {};
	const { policies: _policies, namespace: _namespace, tls, ...listenerFields } = rest;
	return cleanGatewayListener({
		...listenerFields,
		protocol: gatewayProtocolFromLegacyListener(protocol),
		tls: protocol === 'HTTPS' || protocol === 'TLS' ? tls : null,
		...policies,
		name: migratedListenerName(listener, listenerIndex)
	} as TrafficGatewayListener);
}

function migratedSingleListenerGateway(
	listener: TrafficListener,
	port: number | null | undefined
): TrafficGateway {
	const {
		routes: _routes,
		tcpRoutes: _tcpRoutes,
		protocol,
		name: _name,
		namespace: _namespace,
		hostname: _hostname,
		...rest
	} = listener;
	const policies = rest.policies && typeof rest.policies === 'object' ? rest.policies : {};
	const { policies: _policies, tls, ...gatewayFields } = rest;
	return cleanGateway({
		...gatewayFields,
		port,
		protocol: gatewayProtocolFromLegacyListener(protocol),
		tls: protocol === 'HTTPS' || protocol === 'TLS' ? tls : null,
		...policies
	} as TrafficGateway);
}

function migratedRoute(route: TrafficRoute, gatewayRef: string | undefined): LocalAttachedRoute {
	const migrated = {
		...structuredClone(route)
	} as LocalAttachedRoute;
	if (gatewayRef) migrated.gateways = gatewayRef;
	return migrated;
}

function migratedTcpRoute(
	route: TrafficTcpRoute,
	gatewayRef: string | undefined
): LocalAttachedTCPRoute {
	const migrated = {
		...structuredClone(route)
	} as LocalAttachedTCPRoute;
	if (gatewayRef) migrated.gateways = gatewayRef;
	return migrated;
}

function gatewayProtocolFromLegacyListener(protocol: TrafficListener['protocol'] | undefined) {
	return protocol === 'TCP' || protocol === 'TLS' ? protocol : null;
}

function migratedListenerName(listener: TrafficListener, listenerIndex: number) {
	return listener.name?.trim() || `listener${listenerIndex}`;
}

function convertedRouteGatewayRef(
	gatewayName: string,
	listener: TrafficListener,
	listenerIndex: number,
	listenerlessGateway: boolean,
	implicitDefaultGateway: boolean
) {
	if (implicitDefaultGateway) return undefined;
	if (listenerlessGateway) return gatewayName;
	return `${gatewayName}/${migratedListenerName(listener, listenerIndex)}`;
}

function uniqueGatewayName(gateways: NonNullable<GatewayConfig['gateways']>, base: string) {
	if (!gateways[base]) return base;
	for (let index = 2; ; index += 1) {
		const candidate = `${base}-${index}`;
		if (!gateways[candidate]) return candidate;
	}
}

function gatewaySummary(gateway: TrafficGateway) {
	const port =
		gateway.port != null
			? tr('mcpTraffic.shared.portNumber', { port: gateway.port })
			: tr('mcpTraffic.gateways.portUnset');
	const policies = tr('mcpTraffic.gateways.policyCount', { count: gatewayPolicyCount(gateway) });
	if (gateway.listeners?.length) {
		const listeners = tr('mcpTraffic.gateways.namedListenerCount', {
			count: gateway.listeners.length
		});
		return tr('mcpTraffic.gateways.summaryWithListeners', { port, listeners, policies });
	}
	return tr('mcpTraffic.gateways.summary', { port, policies });
}

function renderInlineCode(text: string) {
	const parts = text.split(/(`[^`]+`)/g);
	const keys = contentKeys(parts);
	return parts.map((part, index) =>
		part.startsWith('`') && part.endsWith('`') ? (
			<code key={keys[index]}>{part.slice(1, -1)}</code>
		) : (
			part
		)
	);
}

function gatewayHasTls(gateway: TrafficGateway) {
	if (gateway.listeners?.length) {
		return gateway.listeners.some(listener => {
			const protocol = effectiveGatewayProtocol(listener);
			return protocol === 'HTTPS' || protocol === 'TLS';
		});
	}
	const protocol = effectiveGatewayProtocol(gateway);
	return protocol === 'HTTPS' || protocol === 'TLS';
}

function gatewayProtocolLabel(gateway: TrafficGateway | TrafficGatewayListener) {
	return effectiveGatewayProtocol(gateway);
}

function gatewayPolicyCount(gateway: TrafficGateway) {
	return Object.keys(gatewayPolicies(gateway)).length;
}

function gatewayListenerName(listener: TrafficGatewayListener, index: number) {
	return listener.name || `listener${index + 1}`;
}

function gatewayListenerPolicyCount(listener: TrafficGatewayListener) {
	return Object.keys(gatewayListenerPolicies(listener)).length;
}

function gatewayPolicies(gateway: TrafficGateway) {
	const {
		listeners: _listeners,
		port: _port,
		tls: _tls,
		bindAddress: _bindAddress,
		protocol: _protocol,
		...policies
	} = gateway;
	// A null or unset field is not a configured policy.
	return Object.fromEntries(
		Object.entries(policies).filter(([, value]) => value != null)
	) as Record<string, unknown>;
}

function withoutGatewayPolicies(gateway: TrafficGateway): TrafficGateway {
	return {
		listeners: gateway.listeners,
		port: gateway.port,
		bindAddress: gateway.bindAddress,
		protocol: gateway.protocol,
		tls: gateway.tls
	};
}

function gatewayListenerPolicies(listener: TrafficGatewayListener) {
	const { name: _name, hostname: _hostname, tls: _tls, ...policies } = listener;
	return policies as Record<string, unknown>;
}

function withoutGatewayListenerPolicies(listener: TrafficGatewayListener): TrafficGatewayListener {
	return {
		name: listener.name,
		hostname: listener.hostname,
		tls: listener.tls
	};
}
