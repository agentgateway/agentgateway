import { Link } from '@tanstack/react-router';
import { Alert, Button, Table, Tag } from 'antd';
import { Eye } from 'lucide-react';

import {
	Drawer,
	EmptyState,
	Panel,
	StatusBanner,
	Tooltip,
	YamlBlock
} from '@/components/Primitives';
import { useStickyQueryParam } from '@/drawerRouteState';
import type { DumpBind, DumpListener, Route, TCPRoute } from '@/gateway-admin';
import { useLocale } from '@/i18n';
import type { AdminConfigDump } from '@/types';

type BackendWithPolicies = {
	backend?: unknown;
	inlinePolicies?: unknown[];
	[key: string]: unknown;
};

type Service = {
	namespace?: string;
	hostname?: string;
	[key: string]: unknown;
};

type TargetedPolicy = {
	key: string;
	name?: { namespace?: string; name?: string } | null;
	target?: unknown;
	policy?: unknown;
	inheritance?: unknown;
	[key: string]: unknown;
};

export type DumpListenerRow = {
	bind: DumpBind;
	listener: DumpListener;
};

type RuntimeDumpListenerRow = DumpListenerRow & {
	conflicted: boolean;
};

export type DumpRouteRow = {
	type: 'HTTP' | 'TCP';
	source: 'listener' | 'mesh' | 'route group';
	bind?: DumpBind;
	listener?: DumpListener;
	route: Route | TCPRoute;
};

export function ReadonlyModeBanner() {
	const { t } = useLocale();
	return (
		<Alert
			className="readonly-mode-banner"
			type="info"
			title={
				<>
					<strong>{t('Readonly mode')}</strong>
					<span>
						{t(
							'Configuration is managed by XDS. This view reflects the active runtime dump; editing is disabled.'
						)}
					</span>
				</>
			}
		/>
	);
}

export function TrafficDumpOverview(props: {
	dump?: AdminConfigDump | null;
	isLoading?: boolean;
	error?: Error | null;
}) {
	const { t } = useLocale();
	const inventory = props.dump ? buildTrafficInventory(props.dump) : null;
	return (
		<Panel className="traffic-dump-panel">
			<div className="traffic-dump-header">
				<div>
					<h3>{t('Runtime traffic')}</h3>
					<p>{t('Active runtime resources from the gateway dump.')}</p>
				</div>
			</div>
			{props.isLoading ? (
				<StatusBanner state="loading" title={t('Loading runtime traffic configuration')} />
			) : props.error ? (
				<StatusBanner state="bad" title={t('Config dump unavailable')}>
					{props.error.message}
				</StatusBanner>
			) : inventory && hasTrafficInventory(inventory) ? (
				<div className="traffic-dump-link-list">
					<Link to="/traffic/listeners">
						<span>{t('Listeners')}</span>
						<strong>{inventory.listeners.length}</strong>
					</Link>
					<Link to="/traffic/routes">
						<span>{t('Routes')}</span>
						<strong>{inventory.routes.length}</strong>
					</Link>
					<Link to="/traffic/policies">
						<span>{t('Policies')}</span>
						<strong>{inventory.policies.length}</strong>
					</Link>
				</div>
			) : (
				<StatusBanner state="warn" title={t('No runtime traffic configuration')} />
			)}
		</Panel>
	);
}

export function TrafficDumpListenersView(props: {
	dump?: AdminConfigDump | null;
	isLoading?: boolean;
	error?: Error | null;
}) {
	const { t } = useLocale();
	const rows = props.dump?.binds.flatMap(buildRuntimeListenerRows) ?? [];
	const [selectedListenerKey, setSelectedListenerKey] = useStickyQueryParam('listener');
	const selectedListener = rows.find(({ listener }) => listener.key === selectedListenerKey);
	return (
		<Panel>
			{props.isLoading ? (
				<StatusBanner state="loading" title={t('Loading traffic listeners')} />
			) : props.error ? (
				<StatusBanner state="bad" title={t('Config dump unavailable')}>
					{props.error.message}
				</StatusBanner>
			) : !rows.length ? (
				<EmptyState
					title={t('No runtime listeners')}
					description={t('No listeners are present in the active gateway dump.')}
				/>
			) : (
				<div className="traffic-bind-list">
					{props.dump?.binds.map(bind => {
						const bindRows = rows.filter(row => row.bind.key === bind.key);
						const conflictCount = bindRows.filter(row => row.conflicted).length;
						return (
							<section className="traffic-bind readonly" key={bind.key}>
								<div className="traffic-bind-header">
									<div>
										<h3>{bindDisplayName(bind.address)}</h3>
										<p>
											{bindRows.length}
											{t(' listeners · ')}
											{listenerRouteCount(bind)} routes
										</p>
									</div>
									<div className="button-row">
										<Tag>{bind.tunnelProtocol ?? 'direct'}</Tag>
										<Tag>{bindProtocolLabel(bind.protocol)}</Tag>
										{conflictCount ? (
											<Tag color="error">
												{conflictCount}
												{t(' listeners involved in port conflicts')}
											</Tag>
										) : null}
									</div>
								</div>
								{bindRows.length ? (
									<RuntimeListenerTable
										rows={bindRows}
										onSelect={listener => setSelectedListenerKey(listener.key)}
									/>
								) : (
									<EmptyState
										title={t('No listeners on this bind')}
										description={t('No listeners are attached to this bind in the runtime dump.')}
									/>
								)}
							</section>
						);
					})}
				</div>
			)}
			{selectedListener ? (
				<ListenerDumpDrawer row={selectedListener} onClose={() => setSelectedListenerKey(null)} />
			) : null}
		</Panel>
	);
}

export function TrafficDumpRoutesView(props: {
	dump?: AdminConfigDump | null;
	isLoading?: boolean;
	error?: Error | null;
}) {
	const { t } = useLocale();
	const inventory = props.dump ? buildTrafficInventory(props.dump) : null;
	const [selectedRouteKey, setSelectedRouteKey] = useStickyQueryParam('route');
	const selectedRoute = inventory?.routes.find(row => row.route.key === selectedRouteKey);
	return (
		<Panel>
			{props.isLoading ? (
				<StatusBanner state="loading" title={t('Loading traffic routes')} />
			) : props.error ? (
				<StatusBanner state="bad" title={t('Config dump unavailable')}>
					{props.error.message}
				</StatusBanner>
			) : !inventory?.routes.length ? (
				<EmptyState
					title={t('No runtime routes')}
					description={t('No routes are present in the active gateway dump.')}
				/>
			) : (
				<Table<DumpRouteRow>
					size="middle"
					rowKey={row => `${row.source}-${row.type}-${row.route.key}`}
					dataSource={inventory.routes}
					pagination={false}
					columns={[
						{
							title: t('Name'),
							key: 'name',
							render: (_, row) => <strong>{routeDisplayName(row.route)}</strong>
						},
						{ title: t('Type'), key: 'type', render: (_, row) => <Tag>{row.type}</Tag> },
						{ title: t('Listener'), key: 'listener', render: (_, row) => routeListenerCell(row) },
						{ title: t('Match'), key: 'match', render: (_, row) => routeMatchSummary(row) },
						{
							title: t('Backends'),
							key: 'backends',
							render: (_, row) => backendListSummary(row.route.backends ?? [])
						},
						{
							title: t('Policies'),
							key: 'policies',
							render: (_, row) => {
								const backends = row.route.backends ?? [];
								return (
									routeInlinePolicies(row.route).length +
									backends.flatMap(backend => backend.inlinePolicies ?? []).length +
									routeTargetedPolicies(row.route, inventory.policies).length
								);
							}
						},
						{
							key: 'actions',
							align: 'right',
							render: (_, row) => (
								<Tooltip content={t('View route')}>
									<Button
										aria-label={t('View {value1}', { value1: routeDisplayName(row.route) })}
										icon={<Eye size={16} />}
										onClick={() => setSelectedRouteKey(row.route.key)}
									/>
								</Tooltip>
							)
						}
					]}
				/>
			)}
			{selectedRoute ? (
				<RouteDumpDrawer
					row={selectedRoute}
					backends={inventory?.backends ?? []}
					policies={inventory?.policies ?? []}
					services={(props.dump?.services ?? []).filter(isService)}
					onClose={() => setSelectedRouteKey(null)}
				/>
			) : null}
		</Panel>
	);
}

function RuntimeListenerTable(props: {
	rows: RuntimeDumpListenerRow[];
	onSelect: (listener: DumpListener) => void;
}) {
	const { t } = useLocale();
	return (
		<Table<RuntimeDumpListenerRow>
			size="middle"
			rowKey={row => row.listener.key}
			dataSource={props.rows}
			pagination={false}
			columns={[
				{
					title: t('Name'),
					key: 'name',
					render: (_, { listener }) => (
						<div className="resource-name-cell">
							<strong>{listenerDisplayName(listener)}</strong>
							<small>{listenerSourceDisplayName(listener)}</small>
						</div>
					)
				},
				{
					title: t('Port conflict'),
					key: 'conflict',
					render: (_, row) => (row.conflicted ? <Tag color="error">{t('Conflict')}</Tag> : '—')
				},
				{
					title: t('Hostname'),
					key: 'hostname',
					render: (_, row) => listenerHostname(row.listener)
				},
				{
					title: t('Protocol'),
					key: 'protocol',
					render: (_, row) => <Tag>{listenerProtocolLabel(row.listener.protocol)}</Tag>
				},
				{
					title: t('Routes'),
					key: 'routes',
					render: (_, row) => listenerRouteObjectCount(row.listener)
				},
				{
					title: t('Backends'),
					key: 'backends',
					render: (_, row) => listenerBackendCount(row.listener)
				},
				{
					key: 'actions',
					align: 'right',
					render: (_, { listener }) => (
						<Tooltip content={t('View listener')}>
							<Button
								aria-label={t('View {value1}', { value1: qualifiedListenerDisplayName(listener) })}
								icon={<Eye size={16} />}
								onClick={() => props.onSelect(listener)}
							/>
						</Tooltip>
					)
				}
			]}
		/>
	);
}

function ListenerDumpDrawer(props: { row: DumpListenerRow; onClose: () => void }) {
	const { t } = useLocale();
	const listener = props.row.listener;
	const routeCount = listenerRouteObjectCount(listener);
	const backendCount = listenerBackendCount(listener);
	return (
		<Drawer title={qualifiedListenerDisplayName(listener)} onClose={props.onClose}>
			<div className="drawer-summary-list">
				<div>
					<span>{t('Bind')}</span>
					<strong>{bindDisplayName(props.row.bind.address)}</strong>
				</div>
				<div>
					<span>{t('Hostname')}</span>
					<strong>{listenerHostname(listener)}</strong>
				</div>
				<div>
					<span>{t('Protocol')}</span>
					<strong>{listenerProtocolLabel(listener.protocol)}</strong>
				</div>
				<div>
					<span>{t('Routes')}</span>
					<strong>{routeCount}</strong>
				</div>
				<div>
					<span>{t('Backends')}</span>
					<strong>{backendCount}</strong>
				</div>
			</div>
			<div className="drawer-yaml-section">
				<h4 className="field-label">{t('Listener YAML')}</h4>
				<YamlBlock value={listenerDumpForDisplay(listener)} />
			</div>
		</Drawer>
	);
}

function RouteDumpDrawer(props: {
	row: DumpRouteRow;
	backends: BackendWithPolicies[];
	policies: TargetedPolicy[];
	services: Service[];
	onClose: () => void;
}) {
	const { t } = useLocale();
	const backends = props.row.route.backends ?? [];
	const policies = routeInlinePolicies(props.row.route);
	const backendPolicies = backends.flatMap(backend => backend.inlinePolicies ?? []);
	const targetedPolicies = routeTargetedPolicies(props.row.route, props.policies);
	const resolvedBackends = resolveRouteBackends(backends, props.backends, props.services);
	return (
		<Drawer title={routeDisplayName(props.row.route)} onClose={props.onClose}>
			<div className="drawer-summary-list">
				<div>
					<span>{t('Type')}</span>
					<strong>{props.row.type}</strong>
				</div>
				<div>
					<span>{t('Listener')}</span>
					<strong>
						{props.row.listener ? listenerDisplayName(props.row.listener) : props.row.source}
					</strong>
				</div>
				<div>
					<span>{t('Match')}</span>
					<strong>{routeMatchSummary(props.row)}</strong>
				</div>
				<div>
					<span>{t('Backends')}</span>
					<strong>{backends.length}</strong>
				</div>
				<div>
					<span>{t('Policies')}</span>
					<strong>{policies.length + backendPolicies.length + targetedPolicies.length}</strong>
				</div>
			</div>
			<div className="drawer-yaml-section">
				<h4 className="field-label">{t('Route YAML')}</h4>
				<YamlBlock value={props.row.route} />
			</div>
			{resolvedBackends.length ? (
				<div className="drawer-yaml-section">
					<h4 className="field-label">{t('Backend YAML')}</h4>
					<YamlBlock
						value={resolvedBackends.length === 1 ? resolvedBackends[0] : resolvedBackends}
					/>
				</div>
			) : null}
		</Drawer>
	);
}

export function buildTrafficInventory(dump: AdminConfigDump) {
	const listeners = (dump.binds ?? []).flatMap(bind =>
		Object.values(bind.listeners ?? {}).map(listener => ({ bind, listener }))
	);
	const routeKeys = new Set<string>();
	const routes: DumpRouteRow[] = [];
	for (const { bind, listener } of listeners) {
		for (const route of Object.values(listener.routes ?? {})) {
			routeKeys.add(route.key);
			routes.push({ type: 'HTTP', source: 'listener', bind, listener, route });
		}
		for (const route of Object.values(listener.tcpRoutes ?? {})) {
			routeKeys.add(route.key);
			routes.push({ type: 'TCP', source: 'listener', bind, listener, route });
		}
	}
	addRouteDump(routes, routeKeys, dump.routes?.httpMesh, 'HTTP', 'mesh');
	addRouteDump(routes, routeKeys, dump.routes?.tcpMesh, 'TCP', 'mesh');
	addRouteDump(routes, routeKeys, dump.routes?.routeGroups, 'HTTP', 'route group');
	return {
		listeners,
		routes,
		policies: (dump.policies ?? []).filter(isTargetedPolicy),
		backends: (dump.backends ?? []).filter(isBackendWithPolicies)
	};
}

function buildRuntimeListenerRows(bind: DumpBind): RuntimeDumpListenerRow[] {
	// XDS dumps currently contain protocol-specific binds. If they start
	// exposing `auto` binds, HTTP/TLS multiplexing must be handled here too.
	const listeners = Object.values(bind.listeners ?? {});
	return listeners.map(listener => ({
		bind,
		listener,
		conflicted: listeners.some(
			peer => peer !== listener && runtimeListenersConflict(listener, peer)
		)
	}));
}

function runtimeListenersConflict(left: DumpListener, right: DumpListener) {
	const leftFamily = listenerProtocolFamily(left);
	const rightFamily = listenerProtocolFamily(right);
	if (leftFamily !== rightFamily) return true;

	// HTTP and TLS-family traffic can be selected by hostname, while opaque
	// protocols such as TCP require the bind to contain exactly one listener.
	if (leftFamily !== 'http' && leftFamily !== 'tls') return true;
	return listenerHostname(left) === listenerHostname(right);
}

function isTargetedPolicy(value: unknown): value is TargetedPolicy {
	return Boolean(
		value && typeof value === 'object' && typeof (value as { key?: unknown }).key === 'string'
	);
}

function isBackendWithPolicies(value: unknown): value is BackendWithPolicies {
	return Boolean(value && typeof value === 'object' && 'backend' in value);
}

function isService(value: unknown): value is Service {
	return Boolean(
		value &&
			typeof value === 'object' &&
			typeof (value as { hostname?: unknown }).hostname === 'string'
	);
}

function addRouteDump(
	rows: DumpRouteRow[],
	seen: Set<string>,
	dump: Record<string, Record<string, Route | TCPRoute>> | undefined,
	type: 'HTTP' | 'TCP',
	source: DumpRouteRow['source']
) {
	for (const group of Object.values(dump ?? {})) {
		for (const route of Object.values(group ?? {})) {
			if (seen.has(route.key)) continue;
			seen.add(route.key);
			rows.push({ type, source, route });
		}
	}
}

export function hasTrafficInventory(inventory: ReturnType<typeof buildTrafficInventory>) {
	return (
		inventory.listeners.length > 0 ||
		inventory.routes.length > 0 ||
		inventory.policies.length > 0 ||
		inventory.backends.length > 0
	);
}

function listenerProtocolLabel(protocol: DumpListener['protocol']) {
	if (typeof protocol === 'string') return protocol;
	return Object.keys(protocol)[0] ?? 'unknown';
}

function listenerProtocolFamily(listener: DumpListener) {
	const protocol = listenerProtocolLabel(listener.protocol);
	return protocol === 'HTTPS' || protocol === 'TLS' ? 'tls' : protocol.toLowerCase();
}

function bindProtocolLabel(protocol: DumpBind['protocol']) {
	if (typeof protocol === 'string') return protocol;
	return Object.keys(protocol)[0] ?? 'unknown';
}

function bindDisplayName(address: string) {
	const port = bindPort(address);
	return port ? `Port ${port}` : address;
}

function bindPort(address: string) {
	const bracketPort = address.match(/^\[[^\]]+\]:(\d+)$/)?.[1];
	if (bracketPort) return bracketPort;
	const suffixPort = address.match(/:(\d+)$/)?.[1];
	if (suffixPort) return suffixPort;
	return null;
}

function routeDisplayName(route: Route | TCPRoute) {
	return route.ruleName || route.name || route.key;
}

function listenerDisplayName(listener: DumpListener) {
	return listener.listenerName || listener.key;
}

function qualifiedListenerDisplayName(listener: DumpListener) {
	return `${listenerSourceDisplayName(listener)} listener ${listenerDisplayName(listener)}`;
}

function listenerSourceDisplayName(listener: DumpListener) {
	return listener.listenerSet
		? `ListenerSet ${listener.listenerSet.namespace}/${listener.listenerSet.name}`
		: `Gateway ${listener.gatewayNamespace}/${listener.gatewayName}`;
}

function listenerHostname(listener: DumpListener) {
	return listener.hostname || '*';
}

function routeListenerCell(row: DumpRouteRow) {
	if (!row.listener) return row.source;
	return (
		<Link className="table-link" to="/traffic/listeners" search={{ listener: row.listener.key }}>
			{listenerDisplayName(row.listener)}
		</Link>
	);
}

function routeInlinePolicies(route: Route | TCPRoute): unknown[] {
	const policies = (route as { inlinePolicies?: unknown[] }).inlinePolicies;
	return Array.isArray(policies) ? policies : [];
}

// Matches the proxy's lookup: policies on the whole route, plus policies on this route's rule.
function routeTargetedPolicies(route: Route | TCPRoute, policies: TargetedPolicy[]) {
	return policies.filter(policy => {
		const target = (policy.target as { route?: Partial<Route> } | null | undefined)?.route;
		return (
			target?.name === route.name &&
			target.namespace === route.namespace &&
			(target.kind ?? null) === (route.kind ?? null) &&
			(target.ruleName == null || target.ruleName === route.ruleName)
		);
	});
}

function routeMatchSummary(row: DumpRouteRow) {
	if (row.type === 'TCP') return hostnamesSummary(row.route.hostnames);
	const route = row.route as Route;
	const first = route.matches?.[0];
	const path = first?.path;
	if (!path || path === 'invalid') return hostnamesSummary(route.hostnames);
	if ('exact' in path) return path.exact;
	if ('regex' in path) return path.regex;
	return path.pathPrefix;
}

function listenerRouteCount(bind: DumpBind) {
	return Object.values(bind.listeners ?? {}).reduce(
		(total, listener) =>
			total +
			Object.keys(listener.routes ?? {}).length +
			Object.keys(listener.tcpRoutes ?? {}).length,
		0
	);
}

function listenerBackendCount(listener: DumpListener) {
	const http = Object.values(listener.routes ?? {}).reduce(
		(total, route) => total + (route.backends?.length ?? 0),
		0
	);
	const tcp = Object.values(listener.tcpRoutes ?? {}).reduce(
		(total, route) => total + (route.backends?.length ?? 0),
		0
	);
	return http + tcp;
}

function listenerRouteObjectCount(listener: DumpListener) {
	return Object.keys(listener.routes ?? {}).length + Object.keys(listener.tcpRoutes ?? {}).length;
}

function listenerDumpForDisplay(listener: DumpListener) {
	const next: Record<string, unknown> = { ...listener };
	delete next.routes;
	delete next.tcpRoutes;
	return next;
}

function resolveRouteBackends(
	routeBackends: unknown[],
	availableBackends: BackendWithPolicies[],
	availableServices: Service[]
) {
	const byName = new Map<string, BackendWithPolicies>();
	for (const backend of availableBackends) {
		const name = backendReferenceName(backend.backend);
		if (name) byName.set(name, backend);
	}
	const servicesByName = new Map<string, Service>();
	for (const service of availableServices) {
		servicesByName.set(normalizeBackendName(`${service.namespace}/${service.hostname}`), service);
	}
	return routeBackends
		.map(backend => {
			const serviceName = routeServiceReferenceName(backend);
			if (serviceName) return servicesByName.get(serviceName);
			const backendName = routeBackendReferenceName(backend);
			return backendName ? byName.get(backendName) : undefined;
		})
		.filter((backend): backend is BackendWithPolicies | Service => Boolean(backend));
}

function routeBackendReferenceName(value: unknown) {
	if (!value || typeof value !== 'object') return null;
	const backend = (value as Record<string, unknown>).backend;
	return typeof backend === 'string' ? normalizeBackendName(backend) : null;
}

function routeServiceReferenceName(value: unknown) {
	if (!value || typeof value !== 'object') return null;
	const service = (value as Record<string, unknown>).service;
	if (!service || typeof service !== 'object') return null;
	const name = (service as Record<string, unknown>).name;
	if (typeof name === 'string') return normalizeBackendName(name);
	if (!name || typeof name !== 'object') return null;
	const record = name as Record<string, unknown>;
	const namespace = typeof record.namespace === 'string' ? record.namespace : 'default';
	const hostname = typeof record.hostname === 'string' ? record.hostname : null;
	return hostname ? normalizeBackendName(`${namespace}/${hostname}`) : null;
}

function backendReferenceName(value: unknown) {
	if (!value || typeof value !== 'object') return null;
	const backendRecord = value as Record<string, unknown>;
	const kind = Object.keys(backendRecord)[0];
	if (!kind) return null;
	const payload = backendRecord[kind];
	if (Array.isArray(payload)) {
		for (const part of payload) {
			const name = resourceName(part);
			if (name) return name;
		}
		return null;
	}
	return resourceName(payload);
}

function resourceName(value: unknown) {
	if (!value || typeof value !== 'object') return null;
	const record = value as Record<string, unknown>;
	const namespace = typeof record.namespace === 'string' ? record.namespace : 'default';
	const name =
		typeof record.name === 'string'
			? record.name
			: typeof record.hostname === 'string'
				? record.hostname
				: null;
	return name ? normalizeBackendName(`${namespace}/${name}`) : null;
}

function normalizeBackendName(value: string) {
	return value.includes('/') ? value : `default/${value}`;
}

function backendListSummary(backends: unknown[]) {
	if (!backends.length) return 'none';
	const labels = backends.map(routeBackendLabel);
	return labels.slice(0, 2).join(', ') + (labels.length > 2 ? ` +${labels.length - 2}` : '');
}

export function routeBackendLabel(value: unknown) {
	if (!value || typeof value !== 'object') return 'unknown';
	const backend = value as Record<string, unknown>;
	if ('backend' in backend) return backendKind(backend.backend);
	if ('service' in backend) {
		const service = backend.service as {
			name?: { namespace?: string; hostname?: string };
			port?: number;
		} | null;
		const namespace = service?.name?.namespace;
		const hostname = service?.name?.hostname;
		const port = service?.port;
		return `${namespace ? `${namespace}/` : ''}${hostname ?? 'service'}${port ? `:${port}` : ''}`;
	}
	if ('routeGroup' in backend) return `route group: ${String(backend.routeGroup)}`;
	if ('invalid' in backend) return 'invalid';
	return backendKind(value);
}

function hostnamesSummary(hostnames: string[] | undefined) {
	if (!hostnames?.length) return '*';
	return (
		hostnames.slice(0, 2).join(', ') + (hostnames.length > 2 ? ` +${hostnames.length - 2}` : '')
	);
}

function backendKind(value: unknown) {
	if (typeof value === 'string') return value;
	if (!value || typeof value !== 'object') return 'unknown';
	const key = Object.keys(value as Record<string, unknown>)[0];
	return key ?? 'unknown';
}
