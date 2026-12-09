import type { ConfigResource } from '@/api/configResourcesApi';
import type { Translate } from '@/i18n';
import type {
	GatewayConfig,
	TrafficBind,
	TrafficGateway,
	TrafficListener,
	TrafficRoute,
	TrafficRouteBackend,
	TrafficTcpRoute,
	TrafficTcpRouteBackend
} from '@/types';

export type RouteKind = 'http' | 'tcp';

/** Traffic gateway resources keyed by name, as `gateways` is written in the config. */
export function trafficGatewayMap(
	resources: ConfigResource<'traffic.gateway'>[] = []
): Record<string, TrafficGateway> {
	return Object.fromEntries(
		resources.map(({ id, value: { name: _, ...gateway } }) => [id, gateway as TrafficGateway])
	);
}

export interface ListenerContext {
	bind: TrafficBind;
	bindIndex: number;
	listener: TrafficListener;
	listenerIndex: number;
}

export interface RouteContext extends ListenerContext {
	kind: RouteKind;
	route: TrafficRoute | TrafficTcpRoute;
	routeIndex: number;
}

export function trafficStats(config: GatewayConfig | undefined) {
	const binds = config?.binds ?? [];
	const gateways = Object.values(config?.gateways ?? {});
	const routes = config?.routes ?? [];
	const topLevelTcpRoutes = config?.tcpRoutes ?? [];
	let listeners = 0;
	let httpRoutes = 0;
	let tcpRoutes = 0;
	let backends = 0;
	let invalidListeners = 0;
	for (const bind of binds) {
		for (const listener of bind.listeners ?? []) {
			listeners += 1;
			const routes = listener.routes ?? [];
			const tcp = listener.tcpRoutes ?? [];
			if (routes.length && tcp.length) invalidListeners += 1;
			httpRoutes += routes.length;
			tcpRoutes += tcp.length;
			for (const route of routes) backends += route.backends?.length ?? 0;
			for (const route of tcp) backends += route.backends?.length ?? 0;
		}
	}
	for (const gateway of gateways) {
		listeners += gateway.listeners?.length || 1;
	}
	httpRoutes += routes.length;
	tcpRoutes += topLevelTcpRoutes.length;
	for (const route of routes) backends += route.backends?.length ?? 0;
	for (const route of topLevelTcpRoutes) backends += route.backends?.length ?? 0;
	return {
		binds: binds.length,
		gateways: gateways.length,
		listeners,
		httpRoutes,
		tcpRoutes,
		backends,
		invalidListeners
	};
}

export function listenerContexts(config: GatewayConfig | undefined): ListenerContext[] {
	return (config?.binds ?? []).flatMap((bind, bindIndex) =>
		(bind.listeners ?? []).map((listener, listenerIndex) => ({
			bind,
			bindIndex,
			listener,
			listenerIndex
		}))
	);
}

export function routeContexts(config: GatewayConfig | undefined): RouteContext[] {
	return listenerContexts(config).flatMap(context => {
		const http = (context.listener.routes ?? []).map((route, routeIndex) => ({
			...context,
			kind: 'http' as const,
			route,
			routeIndex
		}));
		const tcp = (context.listener.tcpRoutes ?? []).map((route, routeIndex) => ({
			...context,
			kind: 'tcp' as const,
			route,
			routeIndex
		}));
		return [...http, ...tcp];
	});
}

export function routeArray(listener: TrafficListener, kind: RouteKind) {
	if (kind === 'http') {
		if (!Array.isArray(listener.routes)) listener.routes = [];
		return listener.routes;
	}
	if (!Array.isArray(listener.tcpRoutes)) listener.tcpRoutes = [];
	return listener.tcpRoutes;
}

export function backendSummary(
	backend: TrafficRouteBackend | TrafficTcpRouteBackend,
	t: Translate
) {
	if (typeof backend === 'string') return backend;
	if ('host' in backend) return String(backend.host);
	if ('service' in backend) {
		const service = backend.service as {
			name: { namespace: string; hostname: string };
			port: number;
		};
		return `${service.name.namespace}/${service.name.hostname}:${service.port}`;
	}
	if ('dynamic' in backend) return t('dynamic');
	if ('backend' in backend) return t('backend ref: {name}', { name: backend.backend });
	if ('mcp' in backend) return t('legacy MCP backend');
	if ('ai' in backend) return t('legacy LLM backend');
	if ('aws' in backend) return t('AWS backend');
	if ('routeGroup' in backend) return t('route group: {name}', { name: backend.routeGroup });
	return t('unsupported backend');
}

export function routeDisplayName(route: TrafficRoute | TrafficTcpRoute, index: number) {
	return route.name?.trim() || route.ruleName?.trim() || `Route ${index + 1}`;
}

export function listenerDisplayName(listener: TrafficListener, index: number) {
	return listener.name?.trim() || `Listener ${index + 1}`;
}

export function pathSummary(route: TrafficRoute | TrafficTcpRoute) {
	if (!('matches' in route)) return 'TCP';
	const first = route.matches?.[0]?.path;
	if (!first || first === 'invalid') return '/';
	if ('pathPrefix' in first) return `${first.pathPrefix}*`;
	if ('exact' in first) return `= ${first.exact}`;
	if ('regex' in first) return `~ ${first.regex}`;
	return '/';
}
