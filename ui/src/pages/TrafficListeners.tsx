import { Button, Input, Table, Tag } from 'antd';
import { Network, Pencil, Plus, Route as RouteIcon, Trash2 } from 'lucide-react';
import { useMemo, useState } from 'react';

import { ConfigDiffSaveActions } from '@/components/ConfigDiffDrawer';
import { LostFieldsWarning, useMergedEdits } from '@/components/EditorContracts';
import { EnumSelector } from '@/components/EnumSelector';
import {
	ButtonLink,
	ConfirmDialog,
	Drawer,
	Dropdown,
	EmptyState,
	Field,
	FieldGroup,
	PageHeader,
	Panel,
	StatusBanner,
	Tooltip
} from '@/components/Primitives';
import { contentKeys } from '@/contentKeys';
import { useStickyQueryParam } from '@/drawerRouteState';
import type { LocalTLSServerConfig } from '@/gateway-config';
import { useConfigDumpMode, useRawGatewayConfig, useUpdateConfig } from '@/hooks';
import { useLocale } from '@/i18n';
import {
	ReadonlyModeBanner,
	TrafficDumpListenersView
} from '@/pages/traffic/TrafficConfigDumpPanel';
import { TrafficPolicySection } from '@/pages/traffic/TrafficPolicySection';
import { type SchemaHelp, useSchemaHelp } from '@/schemaHelp';
import { listenerContexts, listenerDisplayName, trafficStats } from '@/traffic';
import type { GatewayConfig, TrafficBind, TrafficListener } from '@/types';

const protocols = ['HTTP', 'HTTPS', 'TCP', 'TLS', 'HBONE'] as const;

export function TrafficListenersPage() {
	const { t } = useLocale();
	const mode = useConfigDumpMode();
	if (mode.isLoading) {
		return (
			<div className="page-stack">
				<PageHeader
					title={t('Traffic Listeners')}
					description={t('Configure bind ports and listeners for generic HTTP and TCP traffic.')}
				/>
				<Panel>
					<StatusBanner state="loading" title={t('Detecting traffic configuration mode')} />
				</Panel>
			</div>
		);
	}
	if (mode.data?.mode === 'dump') {
		return (
			<div className="page-stack">
				<PageHeader
					title={t('Traffic Listeners')}
					description={t('Read-only listener inventory from the active gateway dump.')}
				/>
				<ReadonlyModeBanner />
				<TrafficDumpListenersView dump={mode.data.dump} />
			</div>
		);
	}
	return <TrafficListenersEditorPage />;
}

function TrafficListenersEditorPage() {
	const { t } = useLocale();
	const config = useRawGatewayConfig();
	const update = useUpdateConfig();
	const help = useSchemaHelp();
	const listeners = useMemo(() => listenerContexts(config.data), [config.data]);
	const stats = trafficStats(config.data);
	const bindKeys = contentKeys((config.data?.binds ?? []).map(bind => String(bind.port)));
	const [bindEditor, setBindEditor] = useState<TrafficBind | null>(null);
	const [listenerEditor, setListenerEditor] = useState<{
		bindIndex: number;
		listenerIndex?: number;
		listener: TrafficListener;
	} | null>(null);
	const [deleting, setDeleting] = useState<
		| {
				kind: 'bind';
				bindIndex: number;
				label: string;
				listenerCount: number;
		  }
		| {
				kind: 'listener';
				bindIndex: number;
				listenerIndex: number;
				label: string;
		  }
		| null
	>(null);
	const [trafficDrawer, setTrafficDrawer] = useStickyQueryParam('drawer');
	const linkedBind = linkedBindEditor(trafficDrawer, config.data?.binds ?? []);
	const linkedListener = linkedListenerEditor(trafficDrawer, config.data?.binds ?? []);
	const activeBindEditor = bindEditor ?? linkedBind;
	const activeListenerEditor = listenerEditor ?? linkedListener;

	function openBindEditor(bind: TrafficBind | null, bindIndex?: number) {
		setListenerEditor(null);
		setBindEditor(null);
		setTrafficDrawer(bind ? `bind:${bindIndex ?? 0}` : 'bind:new');
	}

	function openListenerEditor(
		bindIndex: number,
		listener: TrafficListener | null,
		listenerIndex?: number
	) {
		setBindEditor(null);
		setListenerEditor(null);
		setTrafficDrawer(
			listener && typeof listenerIndex === 'number'
				? `listener:${bindIndex}:${listenerIndex}`
				: `listener:new:${bindIndex}`
		);
	}

	function closeTrafficDrawer() {
		setBindEditor(null);
		setListenerEditor(null);
		setTrafficDrawer(null, 'replace');
	}

	return (
		<div className="page-stack">
			<PageHeader
				title={t('Traffic Listeners')}
				description={t('Configure bind ports and listeners for generic HTTP and TCP traffic.')}
				actions={
					<div className="button-row">
						<Button icon={<Plus size={16} />} onClick={() => openBindEditor(null)}>
							{t('Add bind')}
						</Button>
						<Button
							type="primary"
							icon={<Plus size={16} />}
							disabled={!config.data?.binds?.length}
							onClick={() => openListenerEditor(0, null)}
						>
							{t('Add listener')}
						</Button>
					</div>
				}
			/>

			{update.isError ? (
				<StatusBanner state="bad" title={t('Save failed')}>
					{update.error.message}
				</StatusBanner>
			) : null}
			{update.isSuccess ? <StatusBanner state="ok" title={t('Configuration saved')} /> : null}
			{stats.invalidListeners ? (
				<StatusBanner
					state="warn"
					title={t('{invalidListeners} listener{value2} mix HTTP and TCP routes', {
						invalidListeners: stats.invalidListeners,
						value2: stats.invalidListeners === 1 ? '' : 's'
					})}
				>
					{t(
						'Edit those listeners through raw YAML or split the routes across separate listeners.'
					)}
				</StatusBanner>
			) : null}

			<Panel>
				{config.isLoading ? (
					<StatusBanner state="loading" title={t('Loading traffic listeners')} />
				) : config.isError ? (
					<StatusBanner state="bad" title={t('Configuration API unavailable')}>
						{config.error.message}
					</StatusBanner>
				) : !config.data?.binds?.length ? (
					<EmptyState
						title={t('No legacy binds configured')}
						description={t('Use traffic gateways for new HTTP routing configuration.')}
						action={
							<ButtonLink
								color="primary"
								variant="solid"
								icon={<Network size={16} />}
								to="/traffic/gateways"
							>
								{t('Manage gateways')}
							</ButtonLink>
						}
					/>
				) : (
					<div className="traffic-bind-list">
						{config.data.binds.map((bind, bindIndex) => {
							const bindListeners = listeners.filter(item => item.bindIndex === bindIndex);
							const backendCount = bindListeners.reduce(
								(total, item) => total + listenerBackendCount(item.listener),
								0
							);
							return (
								<section className="traffic-bind" key={bindKeys[bindIndex]}>
									<div className="traffic-bind-header">
										<div>
											<h3>
												{t('Port ')}
												{bind.port}
											</h3>
											<p>
												{t('{listeners} listeners · {routes} routes · {backends} backends', {
													listeners: bindListeners.length,
													routes: listenerRouteCount(bind),
													backends: backendCount
												})}
											</p>
										</div>
										<div className="button-row">
											<Tag>{t(bind.tunnelProtocol ?? 'direct')}</Tag>
											<Tooltip content={t('Add listener')}>
												<Button
													aria-label={t('Add listener')}
													icon={<Plus size={16} />}
													onClick={() => openListenerEditor(bindIndex, null)}
												/>
											</Tooltip>
											<Tooltip content={t('Edit bind')}>
												<Button
													aria-label={t('Edit bind')}
													icon={<Pencil size={16} />}
													onClick={() => openBindEditor(bind, bindIndex)}
												/>
											</Tooltip>
											<Tooltip content={t('Delete bind')}>
												<Button
													danger
													aria-label={t('Delete bind')}
													icon={<Trash2 size={16} />}
													disabled={update.isPending}
													onClick={() =>
														setDeleting({
															kind: 'bind',
															bindIndex,
															label: `Port ${bind.port}`,
															listenerCount: bind.listeners.length
														})
													}
												/>
											</Tooltip>
										</div>
									</div>
									{bind.listeners.length ? (
										<Table<TrafficListener>
											size="middle"
											rowKey={listener => bind.listeners.indexOf(listener)}
											dataSource={bind.listeners}
											pagination={false}
											columns={[
												{
													title: t('Name'),
													key: 'name',
													render: (_, listener, listenerIndex) => (
														<strong>{listenerDisplayName(listener, listenerIndex)}</strong>
													)
												},
												{
													title: t('Hostname'),
													key: 'hostname',
													render: (_, listener) => listener.hostname || '*'
												},
												{
													title: t('Protocol'),
													key: 'protocol',
													render: (_, listener) => <Tag>{listener.protocol ?? 'HTTP'}</Tag>
												},
												{
													title: t('Routes'),
													key: 'routes',
													render: (_, listener) =>
														(listener.routes?.length ?? 0) + (listener.tcpRoutes?.length ?? 0)
												},
												{
													title: t('Backends'),
													key: 'backends',
													render: (_, listener) => listenerBackendCount(listener)
												},
												{
													key: 'actions',
													align: 'right',
													render: (_, listener, listenerIndex) => (
														<div className="row-actions">
															<Tooltip content={t('Add route')}>
																<ButtonLink
																	color="default"
																	variant="outlined"
																	aria-label={t('Add route')}
																	icon={<RouteIcon size={16} />}
																	to="/traffic/routes"
																	search={{ listener: `${bindIndex}:${listenerIndex}` }}
																/>
															</Tooltip>
															<Tooltip content={t('Edit listener')}>
																<Button
																	aria-label={t('Edit listener')}
																	icon={<Pencil size={16} />}
																	onClick={() =>
																		openListenerEditor(bindIndex, listener, listenerIndex)
																	}
																/>
															</Tooltip>
															<Tooltip content={t('Delete listener')}>
																<Button
																	danger
																	aria-label={t('Delete listener')}
																	icon={<Trash2 size={16} />}
																	disabled={update.isPending}
																	onClick={() =>
																		setDeleting({
																			kind: 'listener',
																			bindIndex,
																			listenerIndex,
																			label: listenerDisplayName(listener, listenerIndex)
																		})
																	}
																/>
															</Tooltip>
														</div>
													)
												}
											]}
										/>
									) : (
										<EmptyState
											title={t('No listeners on this bind')}
											description={t('Add a listener to start matching traffic on this port.')}
										/>
									)}
								</section>
							);
						})}
					</div>
				)}
			</Panel>

			{activeBindEditor ? (
				<BindEditor
					key={`${trafficDrawer ?? 'bind-local'}-${activeBindEditor.port}`}
					bind={activeBindEditor}
					config={config.data}
					help={help}
					saving={update.isPending}
					onCancel={closeTrafficDrawer}
					onSave={bind =>
						update.mutate(
							next => {
								if (!Array.isArray(next.binds)) next.binds = [];
								const index = next.binds.findIndex(item => item.port === activeBindEditor.port);
								if (index >= 0) next.binds[index] = bind;
								else next.binds.push(bind);
							},
							{ onSuccess: closeTrafficDrawer }
						)
					}
				/>
			) : null}

			{activeListenerEditor ? (
				<ListenerEditor
					binds={config.data?.binds ?? []}
					config={config.data}
					key={trafficDrawer ?? 'listener-local'}
					editing={activeListenerEditor}
					help={help}
					saving={update.isPending}
					onCancel={closeTrafficDrawer}
					onSave={(bindIndex, listener, listenerIndex) =>
						update.mutate(
							next => {
								const bind = next.binds?.[bindIndex];
								if (!bind) return;
								if (typeof listenerIndex === 'number') bind.listeners[listenerIndex] = listener;
								else bind.listeners.push(listener);
							},
							{ onSuccess: closeTrafficDrawer }
						)
					}
				/>
			) : null}
			{deleting ? (
				<ConfirmDialog
					title={t('Delete {kind}?', { kind: deleting.kind })}
					destructive
					confirmLabel={t('Delete {kind}', { kind: deleting.kind })}
					confirmDisabled={update.isPending}
					onCancel={() => setDeleting(null)}
					onConfirm={() =>
						update.mutate(
							next => {
								if (deleting.kind === 'bind') {
									next.binds = (next.binds ?? []).filter(
										(_, index) => index !== deleting.bindIndex
									);
									return;
								}
								const bind = next.binds?.[deleting.bindIndex];
								if (bind)
									bind.listeners = bind.listeners.filter(
										(_, index) => index !== deleting.listenerIndex
									);
							},
							{ onSuccess: () => setDeleting(null) }
						)
					}
				>
					<p>
						{t('Delete ')}
						<strong>{deleting.label}</strong>?
						{deleting.kind === 'bind' && deleting.listenerCount
							? t(' This also removes {listenerCount} listener{value2} and their routes.', {
									listenerCount: deleting.listenerCount,
									value2: deleting.listenerCount === 1 ? '' : 's'
								})
							: t(' Traffic using it will no longer be served.')}
					</p>
				</ConfirmDialog>
			) : null}
		</div>
	);
}

function BindEditor(props: {
	bind: TrafficBind;
	config?: GatewayConfig;
	help: SchemaHelp;
	saving: boolean;
	onCancel: () => void;
	onSave: (bind: TrafficBind) => void;
}) {
	const { t } = useLocale();
	const [port, setPort] = useState(String(props.bind.port));
	const [error, setError] = useState<string | null>(null);
	const preview: TrafficBind = {
		...props.bind,
		port: Number(port)
	};

	function save() {
		const parsed = Number(port);
		if (!Number.isInteger(parsed) || parsed < 1 || parsed > 65535) {
			setError('Port must be between 1 and 65535.');
			return;
		}
		props.onSave({ ...preview, port: parsed });
	}

	return (
		<Drawer
			title={t('Bind port')}
			onClose={props.onCancel}
			dirty={port !== String(props.bind.port)}
			saving={props.saving}
			footer={requestClose => (
				<ConfigDiffSaveActions
					config={props.config}
					diffTitle={t('Bind config diff')}
					saveLabel={t('Save bind')}
					saving={props.saving}
					onCancel={requestClose}
					onSave={save}
					beforeDiff={() => {
						const parsed = Number(port);
						if (!Number.isInteger(parsed) || parsed < 1 || parsed > 65535) {
							setError('Port must be between 1 and 65535.');
							return false;
						}
						return true;
					}}
					applyDiff={next => {
						if (!Array.isArray(next.binds)) next.binds = [];
						const index = next.binds.findIndex(item => item.port === props.bind.port);
						const parsed = Number(port);
						const bind = { ...preview, port: parsed };
						if (index >= 0) next.binds[index] = bind;
						else next.binds.push(bind);
					}}
				/>
			)}
		>
			{error ? <StatusBanner state="bad" title={error} /> : null}
			<div className="form-grid">
				<Field label={t('Port')} tooltip={props.help.field<TrafficBind>('LocalBind', 'port')}>
					<Input value={port} onChange={event => setPort(event.target.value)} />
				</Field>
			</div>
		</Drawer>
	);
}

function ListenerEditor(props: {
	binds: TrafficBind[];
	config?: GatewayConfig;
	editing: {
		bindIndex: number;
		listenerIndex?: number;
		listener: TrafficListener;
	};
	help: SchemaHelp;
	saving: boolean;
	onCancel: () => void;
	onSave: (bindIndex: number, listener: TrafficListener, listenerIndex?: number) => void;
}) {
	const { t } = useLocale();
	const [bindIndex, setBindIndex] = useState(String(props.editing.bindIndex));
	const [listener, setListener] = useState<TrafficListener>(props.editing.listener);
	const [cert, setCert] = useState(listener.tls?.cert ?? '');
	const [key, setKey] = useState(listener.tls?.key ?? '');
	const draft = JSON.stringify({ bindIndex, listener, cert, key });
	const [initialDraft] = useState(() => draft);
	const protocol = listener.protocol ?? 'HTTP';
	const supportsTcp = protocol === 'TCP' || protocol === 'TLS';
	const preview: TrafficListener = {
		...listener,
		...(supportsTcp
			? { routes: undefined, tcpRoutes: listener.tcpRoutes ?? [] }
			: { routes: listener.routes ?? [], tcpRoutes: undefined }),
		tls:
			cert.trim() || key.trim()
				? { ...(listener.tls ?? {}), cert: cert.trim(), key: key.trim() }
				: null
	};
	const merged = useMergedEdits(
		typeof props.editing.listenerIndex === 'number' ? props.editing.listener : undefined,
		preview,
		['$defs', 'LocalListener']
	);

	return (
		<Drawer
			title={
				typeof props.editing.listenerIndex === 'number' ? t('Edit listener') : t('Add listener')
			}
			onClose={props.onCancel}
			raw={{
				schemaPath: ['$defs', 'LocalListener'],
				value: () => cleanListener(merged.value),
				onChange: value => {
					const next = value as TrafficListener;
					setListener(next);
					setCert(next.tls?.cert ?? '');
					setKey(next.tls?.key ?? '');
					merged.reset(next);
				}
			}}
			dirty={draft !== initialDraft}
			saving={props.saving}
			footer={requestClose => (
				<ConfigDiffSaveActions
					config={props.config}
					diffTitle={t('Listener config diff')}
					saveLabel={t('Save listener')}
					saving={props.saving}
					onCancel={requestClose}
					onSave={() =>
						props.onSave(
							Number(bindIndex),
							cleanListener(merged.value),
							props.editing.listenerIndex
						)
					}
					applyDiff={next => {
						const bind = next.binds?.[Number(bindIndex)];
						if (!bind) return;
						if (typeof props.editing.listenerIndex === 'number') {
							bind.listeners[props.editing.listenerIndex] = cleanListener(merged.value);
						} else {
							bind.listeners.push(cleanListener(merged.value));
						}
					}}
				/>
			)}
		>
			<LostFieldsWarning lost={merged.lost} />
			<div className="form-grid">
				{typeof props.editing.listenerIndex !== 'number' ? (
					<FieldGroup label={t('Bind')} tooltip={t('Bind port this listener is attached to.')}>
						<Dropdown
							ariaLabel={t('Bind')}
							value={bindIndex}
							options={props.binds.map((bind, index) => ({
								value: String(index),
								label: t('Port {port}', { port: bind.port })
							}))}
							onChange={setBindIndex}
						/>
					</FieldGroup>
				) : null}
				<Field
					label={t('Name')}
					path="name"
					tooltip={props.help.field<TrafficListener>('LocalListener', 'name')}
				>
					<Input
						value={listener.name ?? ''}
						onChange={event => setListener({ ...listener, name: event.target.value })}
						placeholder="public-http"
					/>
				</Field>
				<Field
					label={t('Hostname')}
					path="hostname"
					tooltip={props.help.field<TrafficListener>(
						'LocalListener',
						'hostname',
						'Can be an exact hostname or wildcard. Leave blank to match all hostnames.'
					)}
				>
					<Input
						value={listener.hostname ?? ''}
						onChange={event => setListener({ ...listener, hostname: event.target.value || null })}
						placeholder="*"
					/>
				</Field>
				<FieldGroup
					label={t('Protocol')}
					path="protocol"
					tooltip={props.help.field<TrafficListener>('LocalListener', 'protocol')}
				>
					<EnumSelector
						ariaLabel={t('Protocol')}
						value={protocol}
						options={protocols.map(value => ({ value, label: value }))}
						schema={props.help.node(['$defs', 'LocalListener', 'properties', 'protocol'])}
						onChange={value => setListener(makeProtocolListener(listener, value))}
					/>
				</FieldGroup>
			</div>
			<details>
				<summary>TLS</summary>
				<div className="form-grid">
					<Field
						label={t('Certificate')}
						path="tls.cert"
						tooltip={props.help.field<LocalTLSServerConfig>('LocalTLSServerConfig', 'cert')}
					>
						<Input
							value={cert}
							onChange={event => setCert(event.target.value)}
							placeholder="/etc/certs/tls.crt"
						/>
					</Field>
					<Field
						label={t('Key')}
						path="tls.key"
						tooltip={props.help.field<LocalTLSServerConfig>('LocalTLSServerConfig', 'key')}
					>
						<Input
							value={key}
							onChange={event => setKey(event.target.value)}
							placeholder="/etc/certs/tls.key"
						/>
					</Field>
				</div>
			</details>
			<TrafficPolicySection
				title={t('Listener policies')}
				schemaRoot="LocalGatewayPolicy"
				policies={listener.policies as Record<string, unknown> | null | undefined}
				onChange={policies => setListener({ ...listener, policies })}
			/>
		</Drawer>
	);
}

function makeListener(protocol: TrafficListener['protocol']): TrafficListener {
	return makeProtocolListener({ name: '', hostname: null }, protocol);
}

function makeProtocolListener(
	listener: TrafficListener,
	protocol: TrafficListener['protocol']
): TrafficListener {
	const supportsTcp = protocol === 'TCP' || protocol === 'TLS';
	return {
		...listener,
		protocol,
		routes: supportsTcp ? undefined : (listener.routes ?? []),
		tcpRoutes: supportsTcp ? (listener.tcpRoutes ?? []) : undefined
	};
}

function cleanListener(listener: TrafficListener): TrafficListener {
	const next = { ...listener };
	if (!next.name) delete next.name;
	if (!next.hostname) delete next.hostname;
	if (!next.tls) delete next.tls;
	if (!next.routes) delete next.routes;
	if (!next.tcpRoutes) delete next.tcpRoutes;
	if (!next.policies) delete next.policies;
	return next;
}

function listenerRouteCount(bind: TrafficBind) {
	return bind.listeners.reduce(
		(total, listener) => total + (listener.routes?.length ?? 0) + (listener.tcpRoutes?.length ?? 0),
		0
	);
}

function listenerBackendCount(listener: TrafficListener) {
	const http =
		listener.routes?.reduce((total, route) => total + (route.backends?.length ?? 0), 0) ?? 0;
	const tcp =
		listener.tcpRoutes?.reduce((total, route) => total + (route.backends?.length ?? 0), 0) ?? 0;
	return http + tcp;
}

function linkedBindEditor(value: string | null, binds: TrafficBind[]) {
	if (!value?.startsWith('bind:')) return null;
	if (value === 'bind:new') return { port: 8080, listeners: [] } as TrafficBind;
	const bindIndex = Number(value.slice('bind:'.length));
	const bind = Number.isInteger(bindIndex) ? binds[bindIndex] : undefined;
	return bind ? structuredClone(bind) : null;
}

function linkedListenerEditor(value: string | null, binds: TrafficBind[]) {
	if (!value?.startsWith('listener:')) return null;
	const parts = value.split(':');
	if (parts[1] === 'new') {
		const bindIndex = Number(parts[2] ?? 0);
		return Number.isInteger(bindIndex) && binds[bindIndex]
			? { bindIndex, listener: makeListener('HTTP') }
			: null;
	}
	const bindIndex = Number(parts[1]);
	const listenerIndex = Number(parts[2]);
	const listener =
		Number.isInteger(bindIndex) && Number.isInteger(listenerIndex)
			? binds[bindIndex]?.listeners?.[listenerIndex]
			: undefined;
	return listener ? { bindIndex, listenerIndex, listener: structuredClone(listener) } : null;
}
