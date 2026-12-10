import { Link, useLocation } from '@tanstack/react-router';
import { Button, Checkbox, Input, InputNumber, Table, Tag } from 'antd';
import { Pencil, Plus, Route as RouteIcon, Trash2 } from 'lucide-react';
import { useEffect, useMemo, useState } from 'react';

import type { ConfigResource } from '@/api/configResourcesApi';
import { ConfigDiffSaveActions } from '@/components/ConfigDiffDrawer';
import {
	LostFieldsWarning,
	UnsupportedInForm,
	useMergedEdits,
	useRowKeys
} from '@/components/EditorContracts';
import { EnumSelector, type EnumSelectorOption } from '@/components/EnumSelector';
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
import type {
	RouteMatch as GeneratedRouteMatch,
	LocalAttachedRoute,
	LocalAttachedTCPRoute
} from '@/gateway-config';
import {
	resetFinishedSaves,
	useConfigDumpMode,
	useConfigResourcesByKind,
	useDeleteConfigResource,
	useLoadedRow,
	useRawGatewayConfig,
	useRuntimeInfo,
	useUpdateConfig,
	useUpsertConfigResource
} from '@/hooks';
import { tr } from '@/i18n';
import { ReadonlyModeBanner, TrafficDumpRoutesView } from '@/pages/traffic/TrafficConfigDumpPanel';
import { TrafficPolicySection } from '@/pages/traffic/TrafficPolicySection';
import { type SchemaHelp, useSchemaHelp } from '@/schemaHelp';
import {
	pathSummary,
	type RouteContext,
	type RouteKind,
	routeArray,
	routeContexts,
	trafficGatewayMap,
	trafficStats
} from '@/traffic';
import type {
	GatewayConfig,
	TrafficGateway,
	TrafficListener,
	TrafficRoute,
	TrafficRouteBackend,
	TrafficTcpRoute,
	TrafficTcpRouteBackend
} from '@/types';

const pathTypes = ['pathPrefix', 'exact', 'regex'] as const;
type HttpMatch = NonNullable<TrafficRoute['matches']>[number];
type HeaderMatch = NonNullable<HttpMatch['headers']>[number];
type QueryMatch = NonNullable<HttpMatch['query']>[number];
type LocalAttachedGatewayRoute = LocalAttachedRoute | LocalAttachedTCPRoute;
type GatewayRouteRow = {
	kind: RouteKind;
	route: LocalAttachedGatewayRoute;
	routeIndex?: number;
	resourceId?: string;
	database?: boolean;
};

export function TrafficRoutesPage() {
	const mode = useConfigDumpMode();
	const runtime = useRuntimeInfo();
	if (mode.isLoading || runtime.isLoading) {
		return (
			<div className="page-stack">
				<PageHeader
					title={tr('mcpTraffic.routes.title')}
					description={tr('mcpTraffic.routes.description')}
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
					title={tr('mcpTraffic.routes.title')}
					description={tr('mcpTraffic.routes.dumpDescription')}
				/>
				<ReadonlyModeBanner />
				<TrafficDumpRoutesView dump={mode.data.dump} />
			</div>
		);
	}
	return runtime.data?.config && !runtime.data.config.binds ? (
		<GatewayRoutesEditorPage />
	) : (
		<TrafficRoutesEditorPage />
	);
}

function TrafficRoutesEditorPage() {
	const location = useLocation();
	const config = useRawGatewayConfig();
	const update = useUpdateConfig();
	const help = useSchemaHelp();
	const hasLegacyBinds = Boolean(config.data?.binds?.length);
	const routes = useMemo(() => routeContexts(config.data), [config.data]);
	const listeners = useMemo(
		() =>
			(config.data?.binds ?? []).flatMap((bind, bindIndex) =>
				bind.listeners.map((listener, listenerIndex) => ({
					bind,
					bindIndex,
					listener,
					listenerIndex
				}))
			),
		[config.data]
	);
	const stats = trafficStats(config.data);
	const [editing, setEditing] = useState<{
		bindIndex: number;
		listenerIndex: number;
		kind: RouteKind;
		routeIndex?: number;
		route: TrafficRoute | TrafficTcpRoute;
	} | null>(null);
	const [deletingRoute, setDeletingRoute] = useState<RouteContext | null>(null);
	const [openedSearchListener, setOpenedSearchListener] = useState<string | null>(null);
	const [openedSearchRoute, setOpenedSearchRoute] = useState<string | null>(null);
	const searchListener = routeListenerSearch(location.search);
	const searchRoute = routeEditSearch(location.search);

	useEffect(() => {
		if (
			!searchListener ||
			searchRoute ||
			openedSearchListener === searchListener ||
			editing ||
			!listeners.length
		)
			return;
		const selected = listenerFromSearch(searchListener, listeners);
		setOpenedSearchListener(searchListener);
		if (!selected) return;
		const kind = listenerRouteKind(selected.listener);
		setEditing({
			bindIndex: selected.bindIndex,
			listenerIndex: selected.listenerIndex,
			kind,
			route: makeRoute(kind)
		});
	}, [editing, listeners, openedSearchListener, searchListener, searchRoute]);

	useEffect(() => {
		if (!searchRoute || openedSearchRoute === searchRoute || editing || !routes.length) return;
		const selected = routeFromSearch(searchRoute, routes);
		setOpenedSearchRoute(searchRoute);
		if (!selected) return;
		setEditing({
			bindIndex: selected.bindIndex,
			listenerIndex: selected.listenerIndex,
			kind: selected.kind,
			routeIndex: selected.routeIndex,
			route: structuredClone(selected.route)
		});
	}, [editing, openedSearchRoute, routes, searchRoute]);

	function openAddRoute(bindIndex: number, listenerIndex: number, listener: TrafficListener) {
		const kind = listenerRouteKind(listener);
		setEditing({ bindIndex, listenerIndex, kind, route: makeRoute(kind) });
		writeTrafficRouteSearch({ listener: `${bindIndex}:${listenerIndex}` });
	}

	function openEditRoute(context: ReturnType<typeof routeContexts>[number]) {
		setEditing({
			bindIndex: context.bindIndex,
			listenerIndex: context.listenerIndex,
			kind: context.kind,
			routeIndex: context.routeIndex,
			route: structuredClone(context.route)
		});
		writeTrafficRouteSearch({ route: routeSearchValue(context) });
	}

	function closeEditor() {
		setEditing(null);
		setOpenedSearchListener(null);
		setOpenedSearchRoute(null);
		writeTrafficRouteSearch(null, 'replace');
	}

	function cancelEditor() {
		resetFinishedSaves(update);
		closeEditor();
	}

	return (
		<div className="page-stack">
			<PageHeader
				title={tr('mcpTraffic.routes.title')}
				description={tr('mcpTraffic.routes.description')}
				actions={
					listeners.length ? (
						<Button
							type="primary"
							icon={<Plus size={16} />}
							onClick={() => {
								const first = listeners[0];
								openAddRoute(first.bindIndex, first.listenerIndex, first.listener);
							}}
						>
							{tr('mcpTraffic.routes.addRoute')}
						</Button>
					) : undefined
				}
			/>

			{update.isError && !editing ? (
				<StatusBanner state="bad" title={tr('common.saveFailed')}>
					{update.error.message}
				</StatusBanner>
			) : null}
			{update.isSuccess ? (
				<StatusBanner state="ok" title={tr('mcpTraffic.shared.configurationSaved')} />
			) : null}
			{stats.invalidListeners ? (
				<StatusBanner state="warn" title={tr('mcpTraffic.routes.mixedListenersTitle')}>
					{tr('mcpTraffic.routes.mixedListenersDescription')}
				</StatusBanner>
			) : null}

			<Panel>
				{config.isLoading ? (
					<StatusBanner state="loading" title={tr('mcpTraffic.shared.loadingTrafficRoutes')} />
				) : config.isError ? (
					<StatusBanner state="bad" title={tr('mcpTraffic.shared.configurationApiUnavailable')}>
						{config.error?.message}
					</StatusBanner>
				) : !routes.length ? (
					<EmptyState
						title={tr('mcpTraffic.routes.emptyTitle')}
						description={
							hasLegacyBinds
								? tr('mcpTraffic.routes.emptyLegacyDescription')
								: tr('mcpTraffic.listeners.emptyDescription')
						}
						action={
							hasLegacyBinds ? (
								<Button
									type="primary"
									icon={<RouteIcon size={16} />}
									onClick={() => {
										const first = listeners[0];
										if (!first) return;
										openAddRoute(first.bindIndex, first.listenerIndex, first.listener);
									}}
								>
									{tr('mcpTraffic.routes.addRoute')}
								</Button>
							) : (
								<ButtonLink
									color="primary"
									variant="solid"
									icon={<RouteIcon size={16} />}
									to="/traffic/gateways"
								>
									{tr('mcpTraffic.shared.manageGateways')}
								</ButtonLink>
							)
						}
					/>
				) : (
					<Table<RouteContext>
						size="middle"
						rowKey={context =>
							`${context.bindIndex}-${context.listenerIndex}-${context.kind}-${context.routeIndex}`
						}
						dataSource={routes}
						pagination={false}
						columns={[
							{
								title: tr('mcpTraffic.shared.name'),
								key: 'name',
								render: (_, context) => (
									<strong>{localizedRouteDisplayName(context.route, context.routeIndex)}</strong>
								)
							},
							{
								title: tr('mcpTraffic.shared.type'),
								key: 'type',
								render: (_, context) => <Tag>{context.kind.toUpperCase()}</Tag>
							},
							{
								title: tr('mcpTraffic.shared.bind'),
								key: 'bind',
								render: (_, context) => context.bind.port ?? '*'
							},
							{
								title: tr('mcpTraffic.shared.listener'),
								key: 'listener',
								render: (_, context) => (
									<Link
										className="table-link"
										to="/traffic/listeners"
										search={{
											drawer: `listener:${context.bindIndex}:${context.listenerIndex}`
										}}
									>
										{localizedListenerDisplayName(context.listener, context.listenerIndex)}
									</Link>
								)
							},
							{
								title: tr('mcpTraffic.shared.match'),
								key: 'match',
								render: (_, context) =>
									context.kind === 'http' ? httpPathSummary(context.route) : 'TCP'
							},
							{
								title: tr('mcpTraffic.shared.backends'),
								key: 'backends',
								render: (_, context) => backendListSummary(context.route.backends)
							},
							{
								key: 'actions',
								align: 'right',
								render: (_, context) => (
									<div className="row-actions">
										<Tooltip content={tr('mcpTraffic.routes.editRoute')}>
											<Button
												aria-label={tr('mcpTraffic.routes.editRoute')}
												icon={<Pencil size={16} />}
												onClick={() => openEditRoute(context)}
											/>
										</Tooltip>
										<Tooltip content={tr('mcpTraffic.routes.deleteRoute')}>
											<Button
												danger
												aria-label={tr('mcpTraffic.routes.deleteRoute')}
												icon={<Trash2 size={16} />}
												disabled={update.isPending}
												onClick={() => setDeletingRoute(context)}
											/>
										</Tooltip>
									</div>
								)
							}
						]}
					/>
				)}
			</Panel>

			{editing ? (
				<RouteEditor
					config={config.data}
					listeners={listeners}
					editing={editing}
					help={help}
					saving={update.isPending}
					saveError={update.error?.message}
					onCancel={cancelEditor}
					onSave={nextEditing =>
						update.mutate(
							next => {
								const listener =
									next.binds?.[nextEditing.bindIndex]?.listeners?.[nextEditing.listenerIndex];
								if (!listener) return;
								const routes = routeArray(listener, nextEditing.kind);
								if (typeof nextEditing.routeIndex === 'number')
									routes[nextEditing.routeIndex] = nextEditing.route as never;
								else routes.push(nextEditing.route as never);
							},
							{ onSuccess: closeEditor }
						)
					}
				/>
			) : null}
			{deletingRoute ? (
				<ConfirmDialog
					title={tr('mcpTraffic.routes.deleteConfirmTitle')}
					destructive
					confirmLabel={tr('mcpTraffic.routes.deleteRoute')}
					confirmDisabled={update.isPending}
					onCancel={() => setDeletingRoute(null)}
					onConfirm={() =>
						update.mutate(
							next => {
								const listener =
									next.binds?.[deletingRoute.bindIndex]?.listeners?.[deletingRoute.listenerIndex];
								if (!listener) return;
								const routes = routeArray(listener, deletingRoute.kind);
								routes.splice(deletingRoute.routeIndex, 1);
							},
							{ onSuccess: () => setDeletingRoute(null) }
						)
					}
				>
					<p>
						{renderDeleteRouteBody(
							localizedRouteDisplayName(deletingRoute.route, deletingRoute.routeIndex)
						)}
					</p>
				</ConfirmDialog>
			) : null}
		</div>
	);
}

function GatewayRoutesEditorPage() {
	const runtime = useRuntimeInfo();
	const hybrid = runtime.data?.ui.configStoreMode === 'hybrid';
	const gatewayQuery = useConfigResourcesByKind('traffic.gateway');
	const routeQuery = useConfigResourcesByKind('traffic.route');
	const tcpRouteQuery = useConfigResourcesByKind('traffic.tcpRoute');
	const queries = [gatewayQuery, routeQuery, tcpRouteQuery];
	const isLoading = queries.some(query => query.isLoading);
	const forbidden = queries.some(query => query.forbidden);
	const upsertResource = useUpsertConfigResource();
	const deleteResource = useDeleteConfigResource();
	const help = useSchemaHelp();
	const gateways = useMemo(
		() => trafficGatewayMap(gatewayQuery.data?.resources),
		[gatewayQuery.data]
	);
	const routes = useMemo<GatewayRouteRow[]>(() => {
		const rows = (kind: RouteKind, resources: ConfigResource[] = []) =>
			resources.map((resource, routeIndex) => ({
				kind,
				route: resource.value as LocalAttachedGatewayRoute,
				routeIndex,
				// Unnamed file routes are listed by position and are read-only here.
				resourceId: resource.id.startsWith('@index:') ? undefined : resource.id,
				database: resource.source === 'database'
			}));
		return [
			...rows('http', routeQuery.data?.resources),
			...rows('tcp', tcpRouteQuery.data?.resources)
		];
	}, [routeQuery.data, tcpRouteQuery.data]);
	const [editing, setEditing] = useState<{
		kind: RouteKind;
		routeIndex?: number;
		resourceId?: string;
		route: LocalAttachedGatewayRoute;
	} | null>(null);
	const editingFileDiff =
		Boolean(editing) &&
		!(hybrid && (!editing?.resourceId || databaseRoute(editing.kind, editing.resourceId)));
	const rawConfig = useRawGatewayConfig({ enabled: editingFileDiff });
	const error = runtime.error ?? queries.find(query => query.error)?.error ?? rawConfig.error;
	const httpGatewayOptions = gatewayReferenceOptions(gateways, 'http');
	const tcpGatewayOptions = gatewayReferenceOptions(gateways, 'tcp');
	const hasGatewayOptions = Boolean(httpGatewayOptions.length || tcpGatewayOptions.length);
	const saveError = upsertResource.error?.message ?? deleteResource.error?.message ?? null;
	const saved = upsertResource.isSuccess || deleteResource.isSuccess;

	const editingRow = useLoadedRow(
		editing?.kind === 'tcp' ? tcpRouteQuery.data?.resources : routeQuery.data?.resources,
		editing?.kind === 'tcp' ? 'traffic.tcpRoute' : 'traffic.route',
		editing?.resourceId
	);

	function openAddRoute(kind: RouteKind) {
		const gatewayOptions = kind === 'http' ? httpGatewayOptions : tcpGatewayOptions;
		setEditing({
			kind,
			route: {
				gateways: gatewayOptions[0]?.value,
				...(makeRoute(kind) as LocalAttachedGatewayRoute)
			}
		});
	}

	function closeEditor() {
		setEditing(null);
	}

	function cancelEditor() {
		resetFinishedSaves(upsertResource);
		closeEditor();
	}

	function databaseRoute(kind: RouteKind, resourceId: string | undefined) {
		return routes.some(row => row.kind === kind && row.resourceId === resourceId && row.database);
	}

	return (
		<div className="page-stack">
			<PageHeader
				title={tr('mcpTraffic.routes.title')}
				description={tr('mcpTraffic.routes.gatewayDescription')}
				actions={
					<Button
						type="primary"
						icon={<Plus size={16} />}
						disabled={!hasGatewayOptions}
						onClick={() => openAddRoute(httpGatewayOptions.length ? 'http' : 'tcp')}
					>
						{tr('mcpTraffic.routes.addRoute')}
					</Button>
				}
			/>

			{saveError && !editing ? (
				<StatusBanner state="bad" title={tr('common.saveFailed')}>
					{saveError}
				</StatusBanner>
			) : null}
			{saved ? (
				<StatusBanner state="ok" title={tr('mcpTraffic.shared.configurationSaved')} />
			) : null}

			<Panel>
				{isLoading ? (
					<StatusBanner state="loading" title={tr('mcpTraffic.shared.loadingTrafficRoutes')} />
				) : error ? (
					<StatusBanner state="bad" title={tr('mcpTraffic.shared.configurationApiUnavailable')}>
						{error.message}
					</StatusBanner>
				) : forbidden ? (
					<StatusBanner state="warn" title={tr('mcpTraffic.routes.hiddenTitle')}>
						{tr('mcpTraffic.routes.hiddenDescription')}
					</StatusBanner>
				) : !hasGatewayOptions ? (
					<EmptyState
						title={tr('mcpTraffic.routes.noGatewaysTitle')}
						description={tr('mcpTraffic.routes.noGatewaysDescription')}
						action={
							<ButtonLink
								color="primary"
								variant="solid"
								icon={<RouteIcon size={16} />}
								to="/traffic/gateways"
							>
								{tr('mcpTraffic.shared.manageGateways')}
							</ButtonLink>
						}
					/>
				) : !routes.length ? (
					<EmptyState
						title={tr('mcpTraffic.routes.emptyTitle')}
						description={tr('mcpTraffic.routes.emptyGatewayRoutesDescription')}
						action={
							<Button
								type="primary"
								icon={<RouteIcon size={16} />}
								onClick={() => openAddRoute(httpGatewayOptions.length ? 'http' : 'tcp')}
							>
								{tr('mcpTraffic.routes.addRoute')}
							</Button>
						}
					/>
				) : (
					<Table<GatewayRouteRow>
						size="middle"
						rowKey={row => `${row.kind}-${row.resourceId ?? row.routeIndex}`}
						dataSource={routes}
						pagination={false}
						columns={[
							{
								title: tr('mcpTraffic.shared.name'),
								key: 'name',
								render: (_, row) => (
									<strong>{localizedRouteDisplayName(row.route, row.routeIndex ?? 0)}</strong>
								)
							},
							{
								title: tr('mcpTraffic.routes.kind'),
								key: 'kind',
								render: (_, row) => <Tag>{row.kind.toUpperCase()}</Tag>
							},
							{
								title: tr('mcpTraffic.routes.gateway'),
								key: 'gateway',
								render: (_, row) =>
									effectiveGatewayRouteRef(row.route, gateways, row.kind) ||
									tr('mcpTraffic.routes.unassigned')
							},
							{
								title: tr('mcpTraffic.shared.match'),
								key: 'match',
								render: (_, row) => (row.kind === 'http' ? httpPathSummary(row.route) : 'TCP')
							},
							{
								title: tr('mcpTraffic.shared.backends'),
								key: 'backends',
								render: (_, row) => backendListSummary(row.route.backends)
							},
							{
								key: 'actions',
								align: 'right',
								render: (_, { kind, route, routeIndex, resourceId }) => (
									<div className="row-actions">
										<Tooltip
											content={
												resourceId
													? tr('mcpTraffic.routes.editRoute')
													: tr('mcpTraffic.routes.unnamedEditDisabled')
											}
										>
											<Button
												aria-label={tr('mcpTraffic.routes.editRoute')}
												icon={<Pencil size={16} />}
												disabled={!resourceId}
												onClick={() =>
													setEditing({
														kind,
														routeIndex,
														resourceId,
														route: structuredClone(route)
													})
												}
											/>
										</Tooltip>
										<Tooltip
											content={
												!resourceId
													? tr('mcpTraffic.routes.unnamedDeleteDisabled')
													: hybrid && !databaseRoute(kind, resourceId)
														? tr('mcpTraffic.routes.fileOwnedDeleteDisabled')
														: tr('mcpTraffic.routes.deleteRoute')
											}
										>
											<Button
												danger
												aria-label={tr('mcpTraffic.routes.deleteRoute')}
												icon={<Trash2 size={16} />}
												disabled={!resourceId || (hybrid && !databaseRoute(kind, resourceId))}
												onClick={() => {
													if (!resourceId) return;
													deleteResource.mutate({
														kind: kind === 'http' ? 'traffic.route' : 'traffic.tcpRoute',
														id: resourceId
													});
												}}
											/>
										</Tooltip>
									</div>
								)
							}
						]}
					/>
				)}
			</Panel>

			{editing ? (
				<GatewayRouteEditor
					config={rawConfig.data}
					gateways={gateways}
					editing={editing}
					help={help}
					saving={upsertResource.isPending || deleteResource.isPending}
					saveError={upsertResource.error?.message}
					onCancel={cancelEditor}
					databaseBacked={
						hybrid && (!editing.resourceId || databaseRoute(editing.kind, editing.resourceId))
					}
					onSave={nextEditing => {
						const name = nextEditing.route.name?.trim();
						if (!name) return;
						if (nextEditing.kind === 'http') {
							const { name: _name, ...route } = nextEditing.route as LocalAttachedRoute;
							upsertResource.mutate(
								{
									kind: 'traffic.route',
									value: {
										...route,
										name
									},
									previousId: nextEditing.resourceId,
									row: editingRow
								},
								{ onSuccess: closeEditor }
							);
						} else {
							const { name: _name, ...route } = nextEditing.route as LocalAttachedTCPRoute;
							upsertResource.mutate(
								{
									kind: 'traffic.tcpRoute',
									value: {
										...route,
										name
									},
									previousId: nextEditing.resourceId,
									row: editingRow
								},
								{ onSuccess: closeEditor }
							);
						}
					}}
				/>
			) : null}
		</div>
	);
}

function GatewayRouteEditor(props: {
	config?: GatewayConfig;
	gateways: Record<string, TrafficGateway>;
	editing: {
		kind: RouteKind;
		routeIndex?: number;
		resourceId?: string;
		route: LocalAttachedGatewayRoute;
	};
	help: SchemaHelp;
	saving: boolean;
	databaseBacked?: boolean;
	saveError?: string;
	onCancel: () => void;
	onSave: (editing: {
		kind: RouteKind;
		routeIndex?: number;
		resourceId?: string;
		route: LocalAttachedGatewayRoute;
	}) => void;
}) {
	const [kind, setKind] = useState<RouteKind>(props.editing.kind);
	const [route, setRoute] = useState<LocalAttachedGatewayRoute>(props.editing.route);
	const gatewayOptions = gatewayReferenceOptions(props.gateways, kind);
	const [gateway, setGateway] = useState(
		effectiveGatewayRouteRef(props.editing.route, props.gateways, kind)
	);
	const multipleGateways = Array.isArray(route.gateways) && route.gateways.length > 1;
	const preview = cleanGatewayRoute(
		{
			...route,
			gateways: multipleGateways
				? route.gateways
				: implicitDefaultRouteGateway(route, props.gateways, gateway, kind)
					? undefined
					: gateway
		} as LocalAttachedGatewayRoute,
		kind
	);
	const merged = useMergedEdits(
		props.editing.resourceId || typeof props.editing.routeIndex === 'number'
			? props.editing.route
			: undefined,
		preview,
		['$defs', kind === 'http' ? 'LocalAttachedRoute' : 'LocalAttachedTCPRoute']
	);

	function save() {
		props.onSave({
			kind,
			routeIndex: props.editing.routeIndex,
			resourceId: props.editing.resourceId,
			route: merged.value
		});
	}

	return (
		<Drawer
			title={
				props.editing.resourceId || typeof props.editing.routeIndex === 'number'
					? tr('mcpTraffic.routes.editRoute')
					: tr('mcpTraffic.routes.addRoute')
			}
			onClose={props.onCancel}
			error={props.saveError}
			raw={{
				schemaPath: ['$defs', kind === 'http' ? 'LocalAttachedRoute' : 'LocalAttachedTCPRoute'],
				value: () => merged.value,
				onChange: value => {
					const next = value as LocalAttachedGatewayRoute;
					setRoute(next);
					merged.reset(next);
					setGateway(effectiveGatewayRouteRef(next, props.gateways, kind));
				},
				empty: makeRoute(kind)
			}}
			footer={
				<ConfigDiffSaveActions
					config={props.config}
					resourceDiff={
						props.databaseBacked
							? {
									original: props.editing.resourceId ? props.editing.route : {},
									modified: merged.value
								}
							: undefined
					}
					diffTitle={tr('mcpTraffic.routes.diffTitle')}
					saveLabel={tr('mcpTraffic.routes.saveRoute')}
					saving={props.saving}
					onCancel={props.onCancel}
					onSave={save}
					applyDiff={next => {
						if (kind === 'http') {
							if (!Array.isArray(next.routes)) next.routes = [];
							if (typeof props.editing.routeIndex === 'number') {
								next.routes[props.editing.routeIndex] = merged.value as LocalAttachedRoute;
							} else {
								next.routes.push(merged.value as LocalAttachedRoute);
							}
						} else {
							if (!Array.isArray(next.tcpRoutes)) next.tcpRoutes = [];
							if (typeof props.editing.routeIndex === 'number') {
								next.tcpRoutes[props.editing.routeIndex] = merged.value as LocalAttachedTCPRoute;
							} else {
								next.tcpRoutes.push(merged.value as LocalAttachedTCPRoute);
							}
						}
					}}
				/>
			}
		>
			<LostFieldsWarning lost={merged.lost} />
			{multipleGateways ? (
				<UnsupportedInForm supports={tr('mcpTraffic.routes.supportsSingleGateway')} />
			) : null}
			<div className="route-editor-stack">
				{!props.editing.resourceId && typeof props.editing.routeIndex !== 'number' ? (
					<FieldGroup
						label={tr('mcpTraffic.routes.kind')}
						tooltip={tr('mcpTraffic.routes.kindTooltip')}
					>
						<EnumSelector
							ariaLabel={tr('mcpTraffic.routes.routeKindAria')}
							value={kind}
							options={[
								{ value: 'http', label: 'HTTP' },
								{ value: 'tcp', label: 'TCP' }
							]}
							onChange={value => {
								const nextKind = value as RouteKind;
								const nextOptions = gatewayReferenceOptions(props.gateways, nextKind);
								setKind(nextKind);
								setGateway(nextOptions[0]?.value ?? '');
								setRoute(makeRoute(nextKind) as LocalAttachedGatewayRoute);
								merged.reset(undefined);
							}}
						/>
					</FieldGroup>
				) : null}
				<FieldGroup
					label={tr('mcpTraffic.routes.gateway')}
					path="gateways"
					missing={!gateway}
					tooltip={tr('mcpTraffic.routes.gatewayTooltip')}
				>
					<Dropdown
						ariaLabel={tr('mcpTraffic.routes.gateway')}
						value={gateway}
						options={gatewayOptions}
						onChange={setGateway}
					/>
				</FieldGroup>

				<div className="form-grid">
					<Field
						label={tr('mcpTraffic.shared.name')}
						path="name"
						missing={!route.name?.trim()}
						tooltip={
							kind === 'http'
								? props.help.field<TrafficRoute>('LocalRoute', 'name')
								: props.help.field<TrafficTcpRoute>('LocalTCPRoute', 'name')
						}
					>
						<Input
							value={route.name ?? ''}
							onChange={event => setRoute({ ...route, name: event.target.value })}
							placeholder="api"
						/>
					</Field>
					<Field
						label={tr('mcpTraffic.routes.hostnames')}
						path="hostnames"
						tooltip={
							kind === 'http'
								? props.help.field<TrafficRoute>(
										'LocalRoute',
										'hostnames',
										tr('mcpTraffic.routes.hostnamesTooltip')
									)
								: props.help.field<TrafficTcpRoute>(
										'LocalTCPRoute',
										'hostnames',
										tr('mcpTraffic.routes.hostnamesTooltip')
									)
						}
					>
						<Input
							value={(route.hostnames ?? []).join(', ')}
							onChange={event => setRoute({ ...route, hostnames: splitList(event.target.value) })}
							placeholder="example.com, *.example.com"
						/>
					</Field>
				</div>

				{kind === 'http' ? (
					<HttpMatchEditor
						route={route as TrafficRoute}
						help={props.help}
						onChange={nextRoute => setRoute({ ...route, ...nextRoute })}
					/>
				) : null}

				<RouteBackendsEditor
					kind={kind}
					help={props.help}
					backends={(route.backends ?? []) as Array<TrafficRouteBackend | TrafficTcpRouteBackend>}
					onChange={backends => setRoute({ ...route, backends: backends as never })}
				/>

				<TrafficPolicySection
					title={tr('mcpTraffic.routes.routePolicies')}
					schemaRoot={kind === 'http' ? 'FilterOrPolicy' : 'TCPFilterOrPolicy'}
					policies={route.policies as Record<string, unknown> | null | undefined}
					onChange={policies => setRoute({ ...route, policies })}
				/>
			</div>
		</Drawer>
	);
}

function RouteEditor(props: {
	config?: GatewayConfig;
	listeners: Array<{
		bind: { port?: number | null };
		bindIndex: number;
		listener: TrafficListener;
		listenerIndex: number;
	}>;
	editing: {
		bindIndex: number;
		listenerIndex: number;
		kind: RouteKind;
		routeIndex?: number;
		route: TrafficRoute | TrafficTcpRoute;
	};
	help: SchemaHelp;
	saving: boolean;
	saveError?: string;
	onCancel: () => void;
	onSave: (editing: {
		bindIndex: number;
		listenerIndex: number;
		kind: RouteKind;
		routeIndex?: number;
		route: TrafficRoute | TrafficTcpRoute;
	}) => void;
}) {
	const [listenerKey, setListenerKey] = useState(
		`${props.editing.bindIndex}:${props.editing.listenerIndex}`
	);
	const [kind, setKind] = useState<RouteKind>(props.editing.kind);
	const [route, setRoute] = useState<TrafficRoute | TrafficTcpRoute>(props.editing.route);
	const draft = JSON.stringify({ listenerKey, kind, route });
	const [initialDraft] = useState(() => draft);
	const selectedListener = props.listeners.find(
		item => `${item.bindIndex}:${item.listenerIndex}` === listenerKey
	);
	const effectiveKind = selectedListener ? listenerRouteKind(selectedListener.listener) : kind;
	const merged = useMergedEdits(
		typeof props.editing.routeIndex === 'number' ? props.editing.route : undefined,
		cleanRoute(route, effectiveKind),
		['$defs', effectiveKind === 'http' ? 'LocalRoute' : 'LocalTCPRoute']
	);

	function save() {
		const [bindIndex, listenerIndex] = listenerKey.split(':').map(Number);
		if (!selectedListener) return;
		props.onSave({
			bindIndex,
			listenerIndex,
			kind: effectiveKind,
			routeIndex: props.editing.routeIndex,
			route: merged.value
		});
	}

	return (
		<Drawer
			title={
				typeof props.editing.routeIndex === 'number'
					? tr('mcpTraffic.routes.editRoute')
					: tr('mcpTraffic.routes.addRoute')
			}
			onClose={props.onCancel}
			error={props.saveError}
			raw={{
				schemaPath: ['$defs', effectiveKind === 'http' ? 'LocalRoute' : 'LocalTCPRoute'],
				value: () => merged.value,
				onChange: value => {
					setRoute(value as TrafficRoute | TrafficTcpRoute);
					merged.reset(value);
				},
				empty: makeRoute(effectiveKind)
			}}
			dirty={draft !== initialDraft}
			saving={props.saving}
			footer={requestClose => (
				<ConfigDiffSaveActions
					config={props.config}
					diffTitle={tr('mcpTraffic.routes.diffTitle')}
					saveLabel={tr('mcpTraffic.routes.saveRoute')}
					saving={props.saving}
					onCancel={requestClose}
					onSave={save}
					applyDiff={next => {
						const [bindIndex, listenerIndex] = listenerKey.split(':').map(Number);
						const listener = next.binds?.[bindIndex]?.listeners?.[listenerIndex];
						if (!listener) return;
						const routes = routeArray(listener, effectiveKind);
						if (typeof props.editing.routeIndex === 'number') {
							routes[props.editing.routeIndex] = merged.value as never;
						} else {
							routes.push(merged.value as never);
						}
					}}
				/>
			)}
		>
			<LostFieldsWarning lost={merged.lost} />
			<div className="route-editor-stack">
				{typeof props.editing.routeIndex !== 'number' ? (
					<FieldGroup
						label={tr('mcpTraffic.shared.listener')}
						tooltip={tr('mcpTraffic.routes.listenerTooltip')}
						missing={!selectedListener}
					>
						<Dropdown
							ariaLabel={tr('mcpTraffic.shared.listener')}
							value={listenerKey}
							options={props.listeners.map(item => ({
								value: `${item.bindIndex}:${item.listenerIndex}`,
								label: `:${item.bind.port ?? '*'} · ${localizedListenerDisplayName(item.listener, item.listenerIndex)} · ${listenerRouteKind(item.listener).toUpperCase()}`
							}))}
							onChange={value => {
								setListenerKey(value);
								const nextListener = props.listeners.find(
									item => `${item.bindIndex}:${item.listenerIndex}` === value
								);
								const nextKind = nextListener ? listenerRouteKind(nextListener.listener) : kind;
								setKind(nextKind);
								setRoute(makeRoute(nextKind));
								merged.reset(undefined);
							}}
						/>
					</FieldGroup>
				) : null}

				<div className="form-grid">
					<Field
						label={tr('mcpTraffic.shared.name')}
						path="name"
						tooltip={
							effectiveKind === 'http'
								? props.help.field<TrafficRoute>('LocalRoute', 'name')
								: props.help.field<TrafficTcpRoute>('LocalTCPRoute', 'name')
						}
					>
						<Input
							value={route.name ?? ''}
							onChange={event => setRoute({ ...route, name: event.target.value })}
							placeholder="api"
						/>
					</Field>
					<Field
						label={tr('mcpTraffic.routes.hostnames')}
						path="hostnames"
						tooltip={props.help.field<TrafficRoute>(
							'LocalRoute',
							'hostnames',
							tr('mcpTraffic.routes.hostnamesTooltip')
						)}
					>
						<Input
							value={(route.hostnames ?? []).join(', ')}
							onChange={event => setRoute({ ...route, hostnames: splitList(event.target.value) })}
							placeholder="example.com, *.example.com"
						/>
					</Field>
				</div>

				{effectiveKind === 'http' ? (
					<HttpMatchEditor route={route as TrafficRoute} help={props.help} onChange={setRoute} />
				) : null}

				<RouteBackendsEditor
					kind={effectiveKind}
					help={props.help}
					backends={(route.backends ?? []) as Array<TrafficRouteBackend | TrafficTcpRouteBackend>}
					onChange={backends => setRoute({ ...route, backends: backends as never })}
				/>

				<TrafficPolicySection
					title={tr('mcpTraffic.routes.routePolicies')}
					schemaRoot={effectiveKind === 'http' ? 'FilterOrPolicy' : 'TCPFilterOrPolicy'}
					policies={route.policies as Record<string, unknown> | null | undefined}
					onChange={policies => setRoute({ ...route, policies })}
				/>
			</div>
		</Drawer>
	);
}

function HttpMatchEditor(props: {
	route: TrafficRoute;
	help: SchemaHelp;
	onChange: (route: TrafficRoute) => void;
}) {
	const first = props.route.matches?.[0] ?? { path: { pathPrefix: '/' } };
	const path = first.path && first.path !== 'invalid' ? first.path : { pathPrefix: '/' };
	const pathType = 'regex' in path ? 'regex' : 'exact' in path ? 'exact' : 'pathPrefix';
	const pathValue = 'regex' in path ? path.regex : 'exact' in path ? path.exact : path.pathPrefix;

	function updateFirst(next: typeof first) {
		const rest = props.route.matches?.slice(1) ?? [];
		props.onChange({ ...props.route, matches: [next, ...rest] });
	}

	return (
		<>
			<div className="form-grid">
				<FieldGroup
					label={tr('mcpTraffic.routes.pathMatch')}
					path="matches.0.path"
					tooltip={props.help.field<GeneratedRouteMatch>('RouteMatch', 'path')}
				>
					<EnumSelector
						ariaLabel={tr('mcpTraffic.routes.pathMatch')}
						value={pathType}
						options={pathTypes.map(value => ({
							value,
							label: pathLabel(value)
						}))}
						schema={props.help.node(['$defs', 'RouteMatch', 'properties', 'path'])}
						onChange={value =>
							updateFirst({
								...first,
								path: { [value]: pathValue || '/' }
							} as typeof first)
						}
					/>
				</FieldGroup>
				<Field
					label={tr('mcpTraffic.routes.path')}
					path="matches.0.path"
					tooltip={props.help.field<GeneratedRouteMatch>('RouteMatch', 'path')}
				>
					<Input
						value={pathValue}
						onChange={event =>
							updateFirst({
								...first,
								path: { [pathType]: event.target.value }
							} as typeof first)
						}
						placeholder="/"
					/>
				</Field>
				<Field
					label={tr('mcpTraffic.routes.method')}
					path="matches.0.method"
					tooltip={props.help.field<GeneratedRouteMatch>('RouteMatch', 'method')}
				>
					<Input
						value={first.method ?? ''}
						onChange={event => updateFirst({ ...first, method: event.target.value || undefined })}
						placeholder="GET"
					/>
				</Field>
			</div>
			<div className="form-grid">
				<HeaderConditionsEditor
					headers={first.headers ?? []}
					onChange={headers => updateFirst({ ...first, headers })}
				/>
				<QueryConditionsEditor
					query={first.query ?? []}
					onChange={query => updateFirst({ ...first, query })}
				/>
			</div>
		</>
	);
}

function HeaderConditionsEditor(props: {
	headers: HeaderMatch[];
	onChange: (headers: HeaderMatch[]) => void;
}) {
	const rows = useRowKeys(props.headers.length);
	return (
		<div className="traffic-match-editor">
			<div className="traffic-match-editor-header">
				<div>
					<h4>{tr('mcpTraffic.routes.headers')}</h4>
					<p>{tr('mcpTraffic.routes.headersDescription')}</p>
				</div>
				<Button
					size="small"
					icon={<Plus size={16} />}
					onClick={() => props.onChange([...props.headers, { name: '', value: { exact: '' } }])}
				>
					{tr('mcpTraffic.routes.addHeader')}
				</Button>
			</div>
			{props.headers.length ? (
				<div className="match-header-list">
					{props.headers.map((header, index) => (
						<HeaderConditionRow
							key={rows.keys[index]}
							header={header}
							onChange={next =>
								props.onChange(
									props.headers.map((item, itemIndex) => (itemIndex === index ? next : item))
								)
							}
							onRemove={() => {
								rows.remove(index);
								props.onChange(props.headers.filter((_, itemIndex) => itemIndex !== index));
							}}
						/>
					))}
				</div>
			) : (
				<div className="empty-inline">{tr('mcpTraffic.routes.noHeaderConditions')}</div>
			)}
		</div>
	);
}

function HeaderConditionRow(props: {
	header: HeaderMatch;
	onChange: (header: HeaderMatch) => void;
	onRemove: () => void;
}) {
	const { mode, text } = matchValueParts(props.header.value);
	const setMode = (regex: boolean) =>
		props.onChange({
			...props.header,
			value: regex ? { regex: text } : { exact: text }
		});
	const setText = (next: string) =>
		props.onChange({
			...props.header,
			value: mode === 'regex' ? { regex: next } : { exact: next }
		});

	return (
		<div className="header-match-row">
			<div className="condition-inputs">
				<Input
					aria-label={tr('mcpTraffic.routes.headerName')}
					value={props.header.name}
					onChange={event => props.onChange({ ...props.header, name: event.target.value })}
					placeholder={tr('mcpTraffic.routes.headerName')}
				/>
				<Input
					aria-label={tr('mcpTraffic.routes.headerValue')}
					value={text}
					onChange={event => setText(event.target.value)}
					placeholder={
						mode === 'regex'
							? tr('mcpTraffic.routes.regexValue')
							: tr('mcpTraffic.routes.exactValue')
					}
				/>
			</div>
			<div className="condition-actions">
				<Checkbox checked={mode === 'regex'} onChange={event => setMode(event.target.checked)}>
					{tr('mcpTraffic.routes.regex')}
				</Checkbox>
				<Tooltip content={tr('mcpTraffic.routes.removeHeaderCondition')}>
					<Button
						danger
						aria-label={tr('mcpTraffic.routes.removeHeaderCondition')}
						icon={<Trash2 size={15} />}
						onClick={props.onRemove}
					/>
				</Tooltip>
			</div>
		</div>
	);
}

function QueryConditionsEditor(props: {
	query: QueryMatch[];
	onChange: (query: QueryMatch[]) => void;
}) {
	const rows = useRowKeys(props.query.length);
	return (
		<div className="traffic-match-editor">
			<div className="traffic-match-editor-header">
				<div>
					<h4>{tr('mcpTraffic.routes.query')}</h4>
					<p>{tr('mcpTraffic.routes.queryDescription')}</p>
				</div>
				<Button
					size="small"
					icon={<Plus size={16} />}
					onClick={() => props.onChange([...props.query, { name: '', value: { exact: '' } }])}
				>
					{tr('mcpTraffic.routes.addQuery')}
				</Button>
			</div>
			{props.query.length ? (
				<div className="match-header-list">
					{props.query.map((query, index) => (
						<QueryConditionRow
							key={rows.keys[index]}
							query={query}
							onChange={next =>
								props.onChange(
									props.query.map((item, itemIndex) => (itemIndex === index ? next : item))
								)
							}
							onRemove={() => {
								rows.remove(index);
								props.onChange(props.query.filter((_, itemIndex) => itemIndex !== index));
							}}
						/>
					))}
				</div>
			) : (
				<div className="empty-inline">{tr('mcpTraffic.routes.noQueryConditions')}</div>
			)}
		</div>
	);
}

function QueryConditionRow(props: {
	query: QueryMatch;
	onChange: (query: QueryMatch) => void;
	onRemove: () => void;
}) {
	const { mode, text } = matchValueParts(props.query.value);
	const setMode = (regex: boolean) =>
		props.onChange({
			...props.query,
			value: regex ? { regex: text } : { exact: text }
		});
	const setText = (next: string) =>
		props.onChange({
			...props.query,
			value: mode === 'regex' ? { regex: next } : { exact: next }
		});

	return (
		<div className="header-match-row">
			<div className="condition-inputs">
				<Input
					aria-label={tr('mcpTraffic.routes.queryName')}
					value={props.query.name}
					onChange={event => props.onChange({ ...props.query, name: event.target.value })}
					placeholder={tr('mcpTraffic.routes.queryName')}
				/>
				<Input
					aria-label={tr('mcpTraffic.routes.queryValue')}
					value={text}
					onChange={event => setText(event.target.value)}
					placeholder={
						mode === 'regex'
							? tr('mcpTraffic.routes.regexValue')
							: tr('mcpTraffic.routes.exactValue')
					}
				/>
			</div>
			<div className="condition-actions">
				<Checkbox checked={mode === 'regex'} onChange={event => setMode(event.target.checked)}>
					{tr('mcpTraffic.routes.regex')}
				</Checkbox>
				<Tooltip content={tr('mcpTraffic.routes.removeQueryCondition')}>
					<Button
						danger
						aria-label={tr('mcpTraffic.routes.removeQueryCondition')}
						icon={<Trash2 size={15} />}
						onClick={props.onRemove}
					/>
				</Tooltip>
			</div>
		</div>
	);
}

type EditableBackendKind = 'host' | 'service' | 'backend' | 'dynamic' | 'routeGroup';
type TrafficBackend = TrafficRouteBackend | TrafficTcpRouteBackend;
type HostBackend = TrafficBackend & { host: string };
type BackendReference = TrafficBackend & { backend: string };
type ServiceBackend = TrafficBackend & {
	service: { name: string; port: number };
};
type RouteGroupBackend = TrafficBackend & { routeGroup: string };

function RouteBackendsEditor(props: {
	kind: RouteKind;
	help: SchemaHelp;
	backends: TrafficBackend[];
	onChange: (backends: TrafficBackend[]) => void;
}) {
	const rows = useRowKeys(props.backends.length);
	return (
		<div className="traffic-backend-editor">
			<div className="traffic-match-editor-header">
				<div>
					<h4>{tr('mcpTraffic.shared.backends')}</h4>
					<p>{tr('mcpTraffic.routes.backendsDescription')}</p>
				</div>
				<Button
					size="small"
					icon={<Plus size={16} />}
					onClick={() => props.onChange([...props.backends, makeBackend(props.kind, 'host')])}
				>
					{tr('mcpTraffic.routes.addBackend')}
				</Button>
			</div>
			{props.backends.length ? (
				<div className="route-backend-list">
					{props.backends.map((backend, index) => (
						<RouteBackendRow
							key={rows.keys[index]}
							kind={props.kind}
							path={`backends.${index}`}
							help={props.help}
							backend={backend}
							onChange={next =>
								props.onChange(
									props.backends.map((item, itemIndex) => (itemIndex === index ? next : item))
								)
							}
							onRemove={() => {
								rows.remove(index);
								props.onChange(props.backends.filter((_, itemIndex) => itemIndex !== index));
							}}
						/>
					))}
				</div>
			) : (
				<div className="empty-inline">{tr('mcpTraffic.routes.noBackendsConfigured')}</div>
			)}
		</div>
	);
}

function RouteBackendRow(props: {
	kind: RouteKind;
	// The backend's path in the route, such as `backends.0`.
	path: string;
	help: SchemaHelp;
	backend: TrafficBackend;
	onChange: (backend: TrafficBackend) => void;
	onRemove: () => void;
}) {
	const type = editableBackendKind(props.backend);
	if (!type || (props.kind === 'tcp' && (type === 'dynamic' || type === 'routeGroup'))) {
		return <UnsupportedInForm supports={tr('mcpTraffic.routes.supportsListedBackends')} />;
	}

	const backend = props.backend;
	const weight = backendWeight(backend);
	const policyRoot = props.kind === 'http' ? 'LocalBackendPolicies' : 'LocalTCPBackendPolicies';
	return (
		<div className="route-backend-row expanded">
			<div className="route-backend-main">
				<div className="route-backend-inputs">
					<FieldGroup
						label={tr('mcpTraffic.routes.targetType')}
						tooltip={props.help.definition(
							props.kind === 'http' ? 'LocalRouteBackend' : 'LocalTCPRouteBackend'
						)}
					>
						<EnumSelector
							ariaLabel={tr('mcpTraffic.routes.backendTargetTypeAria')}
							value={type}
							options={backendKindOptions(props.kind)}
							schema={props.help.node([
								'$defs',
								props.kind === 'http' ? 'LocalRouteBackend' : 'LocalTCPRouteBackend'
							])}
							onChange={value => props.onChange(makeBackend(props.kind, value, backend))}
						/>
					</FieldGroup>
					<Field
						label={tr('mcpTraffic.routes.weight')}
						path={`${props.path}.weight`}
						tooltip={
							props.kind === 'http'
								? props.help.field<TrafficRouteBackend>('LocalRouteBackend', 'weight')
								: props.help.field<TrafficTcpRouteBackend>('LocalTCPRouteBackend', 'weight')
						}
					>
						<InputNumber
							min={1}
							value={weight}
							onChange={value =>
								props.onChange(
									cleanBackendCommon({
										...backend,
										weight: Number(value) || 1
									} as TrafficBackend)
								)
							}
						/>
					</Field>
				</div>
				<BackendTargetFields
					kind={props.kind}
					path={props.path}
					backend={backend}
					targetKind={type}
					help={props.help}
					onChange={props.onChange}
				/>
				<TrafficPolicySection
					title={tr('mcpTraffic.routes.backendPolicies')}
					schemaRoot={policyRoot}
					policies={backendPolicies(backend)}
					onChange={policies =>
						props.onChange(cleanBackendCommon({ ...backend, policies } as TrafficBackend))
					}
				/>
			</div>
			<Tooltip content={tr('mcpTraffic.routes.removeBackend')}>
				<Button
					danger
					aria-label={tr('mcpTraffic.routes.removeBackend')}
					icon={<Trash2 size={15} />}
					onClick={props.onRemove}
				/>
			</Tooltip>
		</div>
	);
}

function BackendTargetFields(props: {
	kind: RouteKind;
	path: string;
	targetKind: EditableBackendKind;
	backend: TrafficBackend;
	help: SchemaHelp;
	onChange: (backend: TrafficBackend) => void;
}) {
	if (props.targetKind === 'host' && isHostBackend(props.backend)) {
		return (
			<div className="route-backend-target-grid single">
				<Field
					label={tr('mcpTraffic.routes.host')}
					path={`${props.path}.host`}
					tooltip={
						props.kind === 'http'
							? props.help.field<TrafficRouteBackend>('LocalRouteBackend', 'host')
							: props.help.field<TrafficTcpRouteBackend>('LocalTCPRouteBackend', 'host')
					}
				>
					<Input
						value={props.backend.host}
						onChange={event =>
							props.onChange(
								cleanBackendCommon({
									...props.backend,
									host: event.target.value.trimStart()
								})
							)
						}
						placeholder="localhost:8080"
					/>
				</Field>
			</div>
		);
	}

	if (props.targetKind === 'backend' && isBackendReference(props.backend)) {
		return (
			<div className="route-backend-target-grid single">
				<Field
					label={tr('mcpTraffic.routes.backendReference')}
					path={`${props.path}.backend`}
					tooltip={
						props.kind === 'http'
							? props.help.field<TrafficRouteBackend>('LocalRouteBackend', 'backend')
							: props.help.field<TrafficTcpRouteBackend>('LocalTCPRouteBackend', 'backend')
					}
				>
					<Input
						value={props.backend.backend}
						onChange={event =>
							props.onChange(
								cleanBackendCommon({
									...props.backend,
									backend: event.target.value.trimStart()
								})
							)
						}
						placeholder="backend-name"
					/>
				</Field>
			</div>
		);
	}

	if (props.targetKind === 'service' && isServiceBackend(props.backend)) {
		const service = props.backend.service;
		const serviceName = splitServiceName(service.name);
		return (
			<div className="route-backend-target-grid service">
				<Field label={tr('mcpTraffic.routes.namespace')} path={`${props.path}.service.name`}>
					<Input
						value={serviceName.namespace}
						onChange={event =>
							props.onChange(
								cleanBackendCommon({
									...props.backend,
									service: {
										...service,
										name: formatServiceName(event.target.value, serviceName.hostname)
									}
								})
							)
						}
						placeholder="default"
					/>
				</Field>
				<Field label={tr('mcpTraffic.shared.hostname')} path={`${props.path}.service.name`}>
					<Input
						value={serviceName.hostname}
						onChange={event =>
							props.onChange(
								cleanBackendCommon({
									...props.backend,
									service: {
										...service,
										name: formatServiceName(serviceName.namespace, event.target.value)
									}
								})
							)
						}
						placeholder="api"
					/>
				</Field>
				<Field label={tr('mcpTraffic.shared.port')} path={`${props.path}.service.port`}>
					<InputNumber
						min={1}
						max={65535}
						value={service.port}
						onChange={value =>
							props.onChange(
								cleanBackendCommon({
									...props.backend,
									service: {
										...service,
										port: Number(value) || 80
									}
								})
							)
						}
					/>
				</Field>
			</div>
		);
	}

	if (props.targetKind === 'routeGroup' && isRouteGroupBackend(props.backend)) {
		return (
			<div className="route-backend-target-grid single">
				<Field label={tr('mcpTraffic.routes.routeGroup')} path={`${props.path}.routeGroup`}>
					<Input
						value={props.backend.routeGroup}
						onChange={event =>
							props.onChange(
								cleanBackendCommon({
									...props.backend,
									routeGroup: event.target.value.trimStart()
								})
							)
						}
						placeholder="shared-routes"
					/>
				</Field>
			</div>
		);
	}

	if (props.targetKind === 'dynamic') {
		return <div className="empty-inline">{tr('mcpTraffic.routes.dynamicBackendEnabled')}</div>;
	}

	return null;
}

function makeRoute(kind: RouteKind): TrafficRoute | TrafficTcpRoute {
	if (kind === 'tcp') return { hostnames: [], backends: [] };
	return {
		hostnames: [],
		matches: [{ path: { pathPrefix: '/' } }],
		backends: []
	};
}

function cleanRoute(route: TrafficRoute | TrafficTcpRoute, kind: RouteKind) {
	const next = { ...route };
	if (!next.name) delete next.name;
	if (!next.ruleName) delete next.ruleName;
	if (!next.hostnames?.length) delete next.hostnames;
	const backends = (
		(next.backends ?? []) as Array<TrafficRouteBackend | TrafficTcpRouteBackend>
	).map(cleanBackend);
	if (backends.length) next.backends = backends as never;
	else delete next.backends;
	if (!next.policies) delete next.policies;
	if (kind === 'http' && 'matches' in next && next.matches) {
		next.matches = next.matches.map(cleanHttpMatch);
	}
	return next;
}

function cleanBackend(backend: TrafficRouteBackend | TrafficTcpRouteBackend) {
	return editableBackendKind(backend) ? cleanBackendCommon(backend) : backend;
}

function backendKindOptions(kind: RouteKind): Array<EnumSelectorOption<EditableBackendKind>> {
	const base: Array<EnumSelectorOption<EditableBackendKind>> = [
		{ value: 'host', label: tr('mcpTraffic.routes.host') },
		{ value: 'service', label: tr('mcpTraffic.routes.service') },
		{ value: 'backend', label: tr('mcpTraffic.routes.backendReference') }
	];
	if (kind === 'tcp') return base;
	return [
		...base,
		{ value: 'dynamic', label: tr('mcpTraffic.routes.dynamic') },
		{ value: 'routeGroup', label: tr('mcpTraffic.routes.routeGroup') }
	];
}

function editableBackendKind(backend: TrafficBackend): EditableBackendKind | null {
	if (!backend || typeof backend !== 'object') return null;
	if (isHostBackend(backend)) return 'host';
	if (isServiceBackend(backend)) return 'service';
	if (isBackendReference(backend)) return 'backend';
	if ('dynamic' in backend) return 'dynamic';
	if (isRouteGroupBackend(backend)) return 'routeGroup';
	return null;
}

function makeBackend(
	kind: RouteKind,
	targetKind: EditableBackendKind,
	previous?: TrafficBackend
): TrafficBackend {
	const common = backendCommon(previous);
	if (targetKind === 'service') {
		return cleanBackendCommon({
			...common,
			service: {
				name: 'default/',
				port: 80
			}
		} as TrafficBackend);
	}
	if (targetKind === 'backend')
		return cleanBackendCommon({ ...common, backend: '' } as TrafficBackend);
	if (targetKind === 'dynamic' && kind === 'http')
		return cleanBackendCommon({ ...common, dynamic: {} } as TrafficBackend);
	if (targetKind === 'routeGroup' && kind === 'http')
		return cleanBackendCommon({ ...common, routeGroup: '' } as TrafficBackend);
	return cleanBackendCommon({ ...common, host: '' } as TrafficBackend);
}

function backendCommon(backend: TrafficBackend | undefined) {
	const common: { weight?: number; policies?: Record<string, unknown> | null } = {};
	if (!backend || typeof backend !== 'object') return common;
	if (typeof backend.weight === 'number' && Number.isFinite(backend.weight) && backend.weight !== 1)
		common.weight = backend.weight;
	if (backend.policies && typeof backend.policies === 'object')
		common.policies = backend.policies as Record<string, unknown>;
	return common;
}

function backendWeight(backend: TrafficBackend) {
	return typeof backend === 'object' &&
		backend &&
		typeof backend.weight === 'number' &&
		Number.isFinite(backend.weight)
		? backend.weight
		: 1;
}

function backendPolicies(backend: TrafficBackend) {
	if (
		!backend ||
		typeof backend !== 'object' ||
		!backend.policies ||
		typeof backend.policies !== 'object'
	)
		return null;
	return backend.policies as Record<string, unknown>;
}

function cleanBackendCommon<T extends TrafficBackend>(backend: T): T {
	if (!backend || typeof backend !== 'object') return backend;
	const next = structuredClone(backend) as TrafficBackend;
	if (typeof next.weight !== 'number' || !Number.isFinite(next.weight) || next.weight === 1)
		delete next.weight;
	if (
		!next.policies ||
		(typeof next.policies === 'object' && Object.keys(next.policies).length === 0)
	)
		delete next.policies;
	if (isHostBackend(next)) next.host = next.host.trimStart();
	if (isBackendReference(next)) next.backend = next.backend.trimStart();
	if (isRouteGroupBackend(next)) next.routeGroup = next.routeGroup.trimStart();
	if (isServiceBackend(next)) {
		const name = splitServiceName(next.service.name);
		next.service = {
			...next.service,
			name: formatServiceName(name.namespace, name.hostname),
			port: Number(next.service.port) || 80
		};
	}
	return next as T;
}

function isHostBackend(backend: TrafficBackend): backend is HostBackend {
	return Boolean(
		backend && typeof backend === 'object' && 'host' in backend && typeof backend.host === 'string'
	);
}

function isBackendReference(backend: TrafficBackend): backend is BackendReference {
	return Boolean(
		backend &&
			typeof backend === 'object' &&
			'backend' in backend &&
			typeof backend.backend === 'string'
	);
}

function isRouteGroupBackend(backend: TrafficBackend): backend is RouteGroupBackend {
	return Boolean(
		backend &&
			typeof backend === 'object' &&
			'routeGroup' in backend &&
			typeof backend.routeGroup === 'string'
	);
}

function isServiceBackend(backend: TrafficBackend): backend is ServiceBackend {
	if (!backend || typeof backend !== 'object' || !('service' in backend)) return false;
	const service = backend.service;
	if (!service || typeof service !== 'object' || !('name' in service) || !('port' in service))
		return false;
	const name = service.name;
	return typeof name === 'string' && typeof service.port === 'number';
}

function splitServiceName(name: string): {
	namespace: string;
	hostname: string;
} {
	const [namespace, hostname] = name.includes('/') ? name.split('/', 2) : ['default', name];
	return {
		namespace: namespace.trim() || 'default',
		hostname: hostname.trimStart()
	};
}

function formatServiceName(namespace: string, hostname: string): string {
	return `${namespace.trim() || 'default'}/${hostname.trimStart()}`;
}

function cleanHttpMatch(match: HttpMatch): HttpMatch {
	const next = { ...match };
	const headers = (next.headers ?? []).filter(header => header.name.trim());
	const query = (next.query ?? []).filter(item => item.name.trim());
	if (headers.length) next.headers = headers;
	else delete next.headers;
	if (query.length) next.query = query;
	else delete next.query;
	if (!next.method) delete next.method;
	return next;
}

function backendListSummary(
	backends: Array<TrafficRouteBackend | TrafficTcpRouteBackend> | null | undefined
) {
	if (!backends?.length) return tr('mcpTraffic.routes.noBackends');
	return backends.map(localizedBackendSummary).join(', ');
}

function localizedBackendSummary(backend: TrafficRouteBackend | TrafficTcpRouteBackend) {
	if (typeof backend === 'string') return backend;
	if ('host' in backend) return String(backend.host);
	if ('service' in backend) {
		const service = backend.service as {
			name: { namespace: string; hostname: string } | string;
			port: number;
		};
		const name =
			typeof service.name === 'string'
				? service.name
				: `${service.name.namespace}/${service.name.hostname}`;
		return `${name}:${service.port}`;
	}
	if ('dynamic' in backend) return tr('mcpTraffic.routes.backendSummaryDynamic');
	if ('backend' in backend)
		return tr('mcpTraffic.routes.backendSummaryRef', { name: String(backend.backend) });
	if ('mcp' in backend) return tr('mcpTraffic.routes.backendSummaryLegacyMcp');
	if ('ai' in backend) return tr('mcpTraffic.routes.backendSummaryLegacyLlm');
	if ('aws' in backend) return tr('mcpTraffic.routes.backendSummaryAws');
	if ('routeGroup' in backend)
		return tr('mcpTraffic.routes.backendSummaryRouteGroup', { name: String(backend.routeGroup) });
	return tr('mcpTraffic.routes.backendSummaryUnsupported');
}

function localizedRouteDisplayName(
	route: TrafficRoute | TrafficTcpRoute | LocalAttachedGatewayRoute,
	index: number
) {
	return (
		route.name?.trim() ||
		route.ruleName?.trim() ||
		tr('mcpTraffic.routes.defaultRouteName', { index: index + 1 })
	);
}

function localizedListenerDisplayName(listener: TrafficListener, index: number) {
	return listener.name?.trim() || tr('mcpTraffic.shared.defaultListenerName', { index: index + 1 });
}

function renderDeleteRouteBody(name: string) {
	const marker = '\uE000';
	const text = tr('mcpTraffic.routes.deleteConfirmBody', { name: marker });
	const [before, ...rest] = text.split(marker);
	if (!rest.length) return text;
	return (
		<>
			{before}
			<strong>{name}</strong>
			{rest.join(marker)}
		</>
	);
}

function httpPathSummary(route: TrafficRoute | TrafficTcpRoute | LocalAttachedGatewayRoute) {
	const matches = (route as TrafficRoute).matches;
	if (!matches?.length) return '/';
	return pathSummary(route as TrafficRoute);
}

function listenerRouteKind(listener: TrafficListener): RouteKind {
	return listener.protocol === 'TCP' || listener.protocol === 'TLS' ? 'tcp' : 'http';
}

function routeListenerSearch(search: unknown) {
	if (!search || typeof search !== 'object') return null;
	const value = (search as { listener?: unknown }).listener;
	return typeof value === 'string' && value.trim() ? value : null;
}

function routeEditSearch(search: unknown) {
	if (!search || typeof search !== 'object') return null;
	const value = (search as { route?: unknown }).route;
	return typeof value === 'string' && value.trim() ? value : null;
}

function listenerFromSearch(
	value: string,
	listeners: Array<{
		bindIndex: number;
		listenerIndex: number;
		listener: TrafficListener;
	}>
) {
	const [bindIndex, listenerIndex] = value.split(':').map(Number);
	if (!Number.isInteger(bindIndex) || !Number.isInteger(listenerIndex)) return undefined;
	return listeners.find(
		item => item.bindIndex === bindIndex && item.listenerIndex === listenerIndex
	);
}

function routeFromSearch(value: string, routes: ReturnType<typeof routeContexts>) {
	const [bindIndex, listenerIndex, kind, routeIndex] = value.split(':');
	const parsedBindIndex = Number(bindIndex);
	const parsedListenerIndex = Number(listenerIndex);
	const parsedRouteIndex = Number(routeIndex);
	if (
		!Number.isInteger(parsedBindIndex) ||
		!Number.isInteger(parsedListenerIndex) ||
		!Number.isInteger(parsedRouteIndex)
	)
		return undefined;
	if (kind !== 'http' && kind !== 'tcp') return undefined;
	return routes.find(
		item =>
			item.bindIndex === parsedBindIndex &&
			item.listenerIndex === parsedListenerIndex &&
			item.kind === kind &&
			item.routeIndex === parsedRouteIndex
	);
}

function routeSearchValue(context: ReturnType<typeof routeContexts>[number]) {
	return `${context.bindIndex}:${context.listenerIndex}:${context.kind}:${context.routeIndex}`;
}

function gatewayReferenceOptions(gateways: Record<string, TrafficGateway>, kind: RouteKind) {
	return Object.entries(gateways).flatMap(([name, gateway]) => {
		const listeners = gateway.listeners ?? [];
		if (!listeners.length) {
			if (gatewayRouteKind(gateway) !== kind) return [];
			return [
				{
					value: name,
					label: name,
					description: gateway.port
						? tr('mcpTraffic.shared.portNumber', { port: gateway.port })
						: undefined
				}
			];
		}
		const compatibleListeners = listeners.filter(listener => gatewayRouteKind(listener) === kind);
		if (!compatibleListeners.length) return [];
		return [
			{
				value: name,
				label: tr('mcpTraffic.routes.allKindListeners', { name, kind: kind.toUpperCase() }),
				description: gateway.port
					? tr('mcpTraffic.shared.portNumber', { port: gateway.port })
					: undefined
			},
			...compatibleListeners.map(listener => {
				const listenerIndex = listeners.indexOf(listener);
				const listenerName = listener.name ?? `listener${listenerIndex}`;
				return {
					value: `${name}/${listenerName}`,
					label: `${name}/${listenerName}`,
					description: listener.hostname ?? undefined
				};
			})
		];
	});
}

function gatewayRouteKind(
	value:
		| NonNullable<GatewayConfig['gateways']>[string]
		| {
				protocol?: 'HTTP' | 'HTTPS' | 'TCP' | 'TLS' | null;
				tls?: unknown;
		  }
): RouteKind {
	const protocol = value.protocol ?? (value.tls ? 'HTTPS' : 'HTTP');
	return protocol === 'TCP' || protocol === 'TLS' ? 'tcp' : 'http';
}

function gatewayRouteRef(route: Pick<LocalAttachedGatewayRoute, 'gateways'>) {
	if (Array.isArray(route.gateways)) return route.gateways[0] ?? '';
	return route.gateways ?? '';
}

function effectiveGatewayRouteRef(
	route: Pick<LocalAttachedGatewayRoute, 'gateways'>,
	gateways: Record<string, TrafficGateway>,
	kind: RouteKind
) {
	return (
		gatewayRouteRef(route) ||
		(gateways.default && gatewayHasRouteKind(gateways.default, kind) ? 'default' : '')
	);
}

function implicitDefaultRouteGateway(
	route: Pick<LocalAttachedGatewayRoute, 'gateways'>,
	gateways: Record<string, TrafficGateway>,
	gateway: string,
	kind: RouteKind
) {
	const defaultGateway = gateways.default;
	return (
		!gatewayRouteRef(route) &&
		gateway === 'default' &&
		defaultGateway &&
		gatewayHasRouteKind(defaultGateway, kind)
	);
}

function gatewayHasRouteKind(
	gateway: NonNullable<GatewayConfig['gateways']>[string],
	kind: RouteKind
) {
	const listeners = gateway.listeners ?? [];
	if (!listeners.length) return gatewayRouteKind(gateway) === kind;
	return listeners.some(listener => gatewayRouteKind(listener) === kind);
}

function cleanGatewayRoute(
	route: LocalAttachedGatewayRoute,
	kind: RouteKind
): LocalAttachedGatewayRoute {
	const next = cleanRoute(route, kind) as LocalAttachedGatewayRoute;
	if (Array.isArray(next.gateways)) {
		next.gateways = next.gateways.filter(Boolean);
		if (next.gateways.length === 1) next.gateways = next.gateways[0];
	}
	if (!next.gateways) delete next.gateways;
	return next;
}

function writeTrafficRouteSearch(
	next: { listener?: string; route?: string } | null,
	mode: 'push' | 'replace' = 'push'
) {
	const url = new URL(window.location.href);
	url.searchParams.delete('listener');
	url.searchParams.delete('route');
	if (next?.listener) url.searchParams.set('listener', next.listener);
	if (next?.route) url.searchParams.set('route', next.route);
	const target = `${url.pathname}${url.search}${url.hash}`;
	if (mode === 'replace') window.history.replaceState(null, '', target);
	else window.history.pushState(null, '', target);
}

function pathLabel(value: string) {
	if (value === 'pathPrefix') return tr('mcpTraffic.routes.pathPrefix');
	if (value === 'exact') return tr('mcpTraffic.routes.pathExact');
	return tr('mcpTraffic.routes.pathRegex');
}

function splitList(value: string) {
	return value
		.split(',')
		.map(item => item.trim())
		.filter(Boolean);
}

function matchValueParts(value: unknown): {
	mode: 'exact' | 'regex';
	text: string;
} {
	if (value === 'invalid') return { mode: 'exact', text: '' };
	if (!value || typeof value !== 'object') return { mode: 'exact', text: '' };
	if ('regex' in value) return { mode: 'regex', text: String(value.regex ?? '') };
	if ('exact' in value) return { mode: 'exact', text: String(value.exact ?? '') };
	return { mode: 'exact', text: '' };
}
