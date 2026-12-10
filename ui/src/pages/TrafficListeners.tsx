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
import { tr } from '@/i18n';
import {
	ReadonlyModeBanner,
	TrafficDumpListenersView
} from '@/pages/traffic/TrafficConfigDumpPanel';
import { TrafficPolicySection } from '@/pages/traffic/TrafficPolicySection';
import { type SchemaHelp, useSchemaHelp } from '@/schemaHelp';
import { listenerContexts, trafficStats } from '@/traffic';
import type { GatewayConfig, TrafficBind, TrafficListener } from '@/types';

const protocols = ['HTTP', 'HTTPS', 'TCP', 'TLS', 'HBONE'] as const;

export function TrafficListenersPage() {
	const mode = useConfigDumpMode();
	if (mode.isLoading) {
		return (
			<div className="page-stack">
				<PageHeader
					title={tr('mcpTraffic.listeners.title')}
					description={tr('mcpTraffic.listeners.description')}
				/>
				<Panel>
					<StatusBanner
						state="loading"
						title={tr('mcpTraffic.shared.detectingTrafficConfigMode')}
					/>
				</Panel>
			</div>
		);
	}
	if (mode.data?.mode === 'dump') {
		return (
			<div className="page-stack">
				<PageHeader
					title={tr('mcpTraffic.listeners.title')}
					description={tr('mcpTraffic.listeners.dumpDescription')}
				/>
				<ReadonlyModeBanner />
				<TrafficDumpListenersView dump={mode.data.dump} />
			</div>
		);
	}
	return <TrafficListenersEditorPage />;
}

function TrafficListenersEditorPage() {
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
				title={tr('mcpTraffic.listeners.title')}
				description={tr('mcpTraffic.listeners.description')}
				actions={
					<div className="button-row">
						<Button icon={<Plus size={16} />} onClick={() => openBindEditor(null)}>
							{tr('mcpTraffic.listeners.addBind')}
						</Button>
						<Button
							type="primary"
							icon={<Plus size={16} />}
							disabled={!config.data?.binds?.length}
							onClick={() => openListenerEditor(0, null)}
						>
							{tr('mcpTraffic.shared.addListener')}
						</Button>
					</div>
				}
			/>

			{update.isError ? (
				<StatusBanner state="bad" title={tr('common.saveFailed')}>
					{update.error.message}
				</StatusBanner>
			) : null}
			{update.isSuccess ? (
				<StatusBanner state="ok" title={tr('mcpTraffic.shared.configurationSaved')} />
			) : null}
			{stats.invalidListeners ? (
				<StatusBanner
					state="warn"
					title={tr('mcpTraffic.listeners.mixedRoutesTitle', { count: stats.invalidListeners })}
				>
					{tr('mcpTraffic.listeners.mixedRoutesDescription')}
				</StatusBanner>
			) : null}

			<Panel>
				{config.isLoading ? (
					<StatusBanner state="loading" title={tr('mcpTraffic.shared.loadingTrafficListeners')} />
				) : config.isError ? (
					<StatusBanner state="bad" title={tr('mcpTraffic.shared.configurationApiUnavailable')}>
						{config.error.message}
					</StatusBanner>
				) : !config.data?.binds?.length ? (
					<EmptyState
						title={tr('mcpTraffic.listeners.emptyTitle')}
						description={tr('mcpTraffic.listeners.emptyDescription')}
						action={
							<ButtonLink
								color="primary"
								variant="solid"
								icon={<Network size={16} />}
								to="/traffic/gateways"
							>
								{tr('mcpTraffic.shared.manageGateways')}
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
							const bindPortLabel = tr('mcpTraffic.shared.portNumber', { port: bind.port });
							return (
								<section className="traffic-bind" key={bindKeys[bindIndex]}>
									<div className="traffic-bind-header">
										<div>
											<h3>{bindPortLabel}</h3>
											<p>
												{tr('mcpTraffic.listeners.bindSummary', {
													listeners: tr('mcpTraffic.shared.listenerCount', {
														count: bindListeners.length
													}),
													routes: tr('mcpTraffic.shared.routeCount', {
														count: listenerRouteCount(bind)
													}),
													backends: tr('mcpTraffic.shared.backendCount', { count: backendCount })
												})}
											</p>
										</div>
										<div className="button-row">
											<Tag>{bind.tunnelProtocol ?? 'direct'}</Tag>
											<Tooltip content={tr('mcpTraffic.shared.addListener')}>
												<Button
													aria-label={tr('mcpTraffic.shared.addListener')}
													icon={<Plus size={16} />}
													onClick={() => openListenerEditor(bindIndex, null)}
												/>
											</Tooltip>
											<Tooltip content={tr('mcpTraffic.listeners.editBind')}>
												<Button
													aria-label={tr('mcpTraffic.listeners.editBind')}
													icon={<Pencil size={16} />}
													onClick={() => openBindEditor(bind, bindIndex)}
												/>
											</Tooltip>
											<Tooltip content={tr('mcpTraffic.listeners.deleteBind')}>
												<Button
													danger
													aria-label={tr('mcpTraffic.listeners.deleteBind')}
													icon={<Trash2 size={16} />}
													disabled={update.isPending}
													onClick={() =>
														setDeleting({
															kind: 'bind',
															bindIndex,
															label: bindPortLabel,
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
													title: tr('mcpTraffic.shared.name'),
													key: 'name',
													render: (_, listener, listenerIndex) => (
														<strong>{localizedListenerDisplayName(listener, listenerIndex)}</strong>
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
													render: (_, listener) => <Tag>{listener.protocol ?? 'HTTP'}</Tag>
												},
												{
													title: tr('nav.routes'),
													key: 'routes',
													render: (_, listener) =>
														(listener.routes?.length ?? 0) + (listener.tcpRoutes?.length ?? 0)
												},
												{
													title: tr('mcpTraffic.shared.backends'),
													key: 'backends',
													render: (_, listener) => listenerBackendCount(listener)
												},
												{
													key: 'actions',
													align: 'right',
													render: (_, listener, listenerIndex) => (
														<div className="row-actions">
															<Tooltip content={tr('mcpTraffic.routes.addRoute')}>
																<ButtonLink
																	color="default"
																	variant="outlined"
																	aria-label={tr('mcpTraffic.routes.addRoute')}
																	icon={<RouteIcon size={16} />}
																	to="/traffic/routes"
																	search={{ listener: `${bindIndex}:${listenerIndex}` }}
																/>
															</Tooltip>
															<Tooltip content={tr('mcpTraffic.shared.editListener')}>
																<Button
																	aria-label={tr('mcpTraffic.shared.editListener')}
																	icon={<Pencil size={16} />}
																	onClick={() =>
																		openListenerEditor(bindIndex, listener, listenerIndex)
																	}
																/>
															</Tooltip>
															<Tooltip content={tr('mcpTraffic.shared.deleteListener')}>
																<Button
																	danger
																	aria-label={tr('mcpTraffic.shared.deleteListener')}
																	icon={<Trash2 size={16} />}
																	disabled={update.isPending}
																	onClick={() =>
																		setDeleting({
																			kind: 'listener',
																			bindIndex,
																			listenerIndex,
																			label: localizedListenerDisplayName(listener, listenerIndex)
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
											title={tr('mcpTraffic.shared.noListenersOnBind')}
											description={tr('mcpTraffic.listeners.noListenersOnBindDescription')}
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
					title={
						deleting.kind === 'bind'
							? tr('mcpTraffic.listeners.deleteBindConfirmTitle')
							: tr('mcpTraffic.listeners.deleteListenerConfirmTitle')
					}
					destructive
					confirmLabel={
						deleting.kind === 'bind'
							? tr('mcpTraffic.listeners.deleteBind')
							: tr('mcpTraffic.shared.deleteListener')
					}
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
						{renderDeleteTargetBody(
							deleting.label,
							deleting.kind === 'bind' ? deleting.listenerCount : 0
						)}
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
	const [port, setPort] = useState(String(props.bind.port));
	const [error, setError] = useState<string | null>(null);
	const preview: TrafficBind = {
		...props.bind,
		port: Number(port)
	};

	function save() {
		const parsed = Number(port);
		if (!Number.isInteger(parsed) || parsed < 1 || parsed > 65535) {
			setError(tr('mcpTraffic.listeners.portRangeError'));
			return;
		}
		props.onSave({ ...preview, port: parsed });
	}

	return (
		<Drawer
			title={tr('mcpTraffic.listeners.bindPortTitle')}
			onClose={props.onCancel}
			dirty={port !== String(props.bind.port)}
			saving={props.saving}
			footer={requestClose => (
				<ConfigDiffSaveActions
					config={props.config}
					diffTitle={tr('mcpTraffic.listeners.bindDiffTitle')}
					saveLabel={tr('mcpTraffic.listeners.saveBind')}
					saving={props.saving}
					onCancel={requestClose}
					onSave={save}
					beforeDiff={() => {
						const parsed = Number(port);
						if (!Number.isInteger(parsed) || parsed < 1 || parsed > 65535) {
							setError(tr('mcpTraffic.listeners.portRangeError'));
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
				<Field
					label={tr('mcpTraffic.shared.port')}
					tooltip={props.help.field<TrafficBind>('LocalBind', 'port')}
				>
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
				typeof props.editing.listenerIndex === 'number'
					? tr('mcpTraffic.shared.editListener')
					: tr('mcpTraffic.shared.addListener')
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
					diffTitle={tr('mcpTraffic.listeners.listenerDiffTitle')}
					saveLabel={tr('mcpTraffic.shared.saveListener')}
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
					<FieldGroup
						label={tr('mcpTraffic.shared.bind')}
						tooltip={tr('mcpTraffic.listeners.bindTooltip')}
					>
						<Dropdown
							ariaLabel={tr('mcpTraffic.shared.bind')}
							value={bindIndex}
							options={props.binds.map((bind, index) => ({
								value: String(index),
								label: tr('mcpTraffic.shared.portNumber', { port: bind.port })
							}))}
							onChange={setBindIndex}
						/>
					</FieldGroup>
				) : null}
				<Field
					label={tr('mcpTraffic.shared.name')}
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
					label={tr('mcpTraffic.shared.hostname')}
					path="hostname"
					tooltip={props.help.field<TrafficListener>(
						'LocalListener',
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
				<FieldGroup
					label={tr('mcpTraffic.shared.protocol')}
					path="protocol"
					tooltip={props.help.field<TrafficListener>('LocalListener', 'protocol')}
				>
					<EnumSelector
						ariaLabel={tr('mcpTraffic.shared.protocol')}
						value={protocol}
						options={protocols.map(value => ({ value, label: value }))}
						schema={props.help.node(['$defs', 'LocalListener', 'properties', 'protocol'])}
						onChange={value => setListener(makeProtocolListener(listener, value))}
					/>
				</FieldGroup>
			</div>
			<details>
				<summary>{tr('mcpTraffic.shared.tls')}</summary>
				<div className="form-grid">
					<Field
						label={tr('mcpTraffic.shared.certificate')}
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
						label={tr('mcpTraffic.shared.key')}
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
				title={tr('mcpTraffic.shared.listenerPolicies')}
				schemaRoot="LocalGatewayPolicy"
				policies={listener.policies as Record<string, unknown> | null | undefined}
				onChange={policies => setListener({ ...listener, policies })}
			/>
		</Drawer>
	);
}

function localizedListenerDisplayName(listener: TrafficListener, index: number) {
	return listener.name?.trim() || tr('mcpTraffic.shared.defaultListenerName', { index: index + 1 });
}

function renderDeleteTargetBody(label: string, listenerCount: number) {
	const marker = '\uE000';
	const text = listenerCount
		? tr('mcpTraffic.listeners.deleteBindWithListenersBody', {
				label: marker,
				count: listenerCount
			})
		: tr('mcpTraffic.listeners.deleteTargetBody', { label: marker });
	const [before, ...rest] = text.split(marker);
	if (!rest.length) return text;
	return (
		<>
			{before}
			<strong>{label}</strong>
			{rest.join(marker)}
		</>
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
