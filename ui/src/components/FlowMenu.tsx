import { useMutation, useQueryClient } from '@tanstack/react-query';
import { useNavigate, useRouter, useRouterState } from '@tanstack/react-router';
import { Button, Dropdown } from 'antd';
import {
	Bot,
	Check,
	ChevronDown,
	CircleAlert,
	Compass,
	type LucideIcon,
	Network,
	Server,
	Shield
} from 'lucide-react';
import { useEffect, useMemo, useState, useSyncExternalStore } from 'react';

import { getRuntimeInfo } from '@/api/runtimeApi';
import { type Flow, type FlowConfig, type FlowStep, flowProgress, flows, stepCheck } from '@/flows';
import {
	useConfigDumpMode,
	useConfigResourcesByKind,
	useEnableSurface,
	useRawGatewayConfig,
	useRuntimeInfo
} from '@/hooks';
import { mcpTargetEndpoints, splitMcpResourceId } from '@/mcp';
import { trafficStats } from '@/traffic';
import type { GatewayConfig } from '@/types';

// Icons match the sidebar.
export const flowIcons: Record<string, LucideIcon> = {
	model: Bot,
	secure: Shield,
	mcp: Server,
	traffic: Network
};

// The MCP Policies step is about who can call which tools.
const mcpAccessPolicies = ['mcpAuthorization', 'authorization'];

const storageKey = 'agentgateway.flow';
const listeners = new Set<() => void>();
// A finished goal stays on screen until its last page is left.
let finished: { id: string; path: string; seen: boolean } | null = null;

type StoredFlow = { id: string; visited: string[] };

function subscribe(listener: () => void) {
	listeners.add(listener);
	window.addEventListener('storage', listener);
	return () => {
		listeners.delete(listener);
		window.removeEventListener('storage', listener);
	};
}

function saveFlow(value: StoredFlow | null) {
	if (value) localStorage.setItem(storageKey, JSON.stringify(value));
	else localStorage.removeItem(storageKey);
	for (const listener of listeners) listener();
}

function parseFlow(raw: string | null): StoredFlow | null {
	try {
		const value = raw ? JSON.parse(raw) : null;
		return value &&
			flows.some(flow => flow.id === value.id) &&
			Array.isArray(value.visited) &&
			value.visited.every((path: unknown) => typeof path === 'string')
			? value
			: null;
	} catch {
		return null;
	}
}

function useFlowConfig(enabled: boolean, binds: boolean): FlowConfig | undefined {
	const options = { enabled };
	const models = useConfigResourcesByKind('llm.model', options);
	const virtualModels = useConfigResourcesByKind('llm.virtualModel', options);
	const apiKeys = useConfigResourcesByKind('llm.apiKey', options);
	const llmPolicies = useConfigResourcesByKind('llm.policy', options);
	const mcpTargets = useConfigResourcesByKind('mcp.target', options);
	const mcpPolicies = useConfigResourcesByKind('mcp.policy', options);
	const routes = useConfigResourcesByKind('traffic.route', options);
	const tcpRoutes = useConfigResourcesByKind('traffic.tcpRoute', options);
	// Binds keep their routes on listeners in the config file.
	const raw = useRawGatewayConfig({ enabled: enabled && binds });
	const loading =
		!enabled ||
		(binds && raw.isLoading) ||
		[models, virtualModels, apiKeys, llmPolicies, mcpTargets, mcpPolicies, routes, tcpRoutes].some(
			query => query.isLoading
		);
	const listenerRoutes = raw.data
		? (stats => stats.httpRoutes + stats.tcpRoutes)(
				trafficStats({ binds: raw.data.binds } as GatewayConfig)
			)
		: 0;
	// A kind that can't be read stays unset, so its step falls back to the visit.
	const unread = (query: { forbidden: boolean; error: unknown }) =>
		query.forbidden || Boolean(query.error);
	const readable = <T,>(query: { forbidden: boolean; error: unknown }, value: () => T) =>
		unread(query) ? undefined : value();
	const config: FlowConfig | undefined = loading
		? undefined
		: {
				models:
					unread(models) && unread(virtualModels)
						? undefined
						: (models.data?.resources.length ?? 0) + (virtualModels.data?.resources.length ?? 0),
				apiKeys: readable(apiKeys, () => apiKeys.data?.resources.length ?? 0),
				llmPolicies: readable(llmPolicies, () =>
					(llmPolicies.data?.resources ?? []).filter(r => r.value).map(r => r.id)
				),
				mcpServers: readable(
					mcpTargets,
					() => mcpTargetEndpoints(mcpTargets.data?.resources).flatMap(e => e.targets).length
				),
				mcpPolicies: readable(
					mcpPolicies,
					() =>
						(mcpPolicies.data?.resources ?? []).filter(
							r => r.value && mcpAccessPolicies.includes(splitMcpResourceId(r.id).name)
						).length
				),
				routes: (binds ? !raw.data : unread(routes) && unread(tcpRoutes))
					? undefined
					: (routes.data?.resources.length ?? 0) +
						(tcpRoutes.data?.resources.length ?? 0) +
						listenerRoutes
			};
	// Keyed on the values, so the visit effect reruns only when a count changes.
	const key = JSON.stringify(config);
	return useMemo(() => (key === undefined ? undefined : (JSON.parse(key) as FlowConfig)), [key]);
}

type PageTarget = { to: string; hash?: string; search?: Record<string, string> };

/** Enables a surface when it is off, and opens pages so their forms read the new URL. */
function useOpenPage() {
	const queryClient = useQueryClient();
	const enableSurface = useEnableSurface();
	const navigate = useNavigate();
	const router = useRouter();
	// One mutation covers the runtime read and the enable, so either error shows.
	const enable = useMutation({
		mutationFn: async (surface: Flow['surface']) => {
			const runtime = await queryClient.ensureQueryData({
				queryKey: ['runtime'],
				queryFn: getRuntimeInfo
			});
			if (!runtime.config?.[surface]) await enableSurface.mutateAsync({ surface });
		}
	});

	async function ensureSurface(surface: Flow['surface']) {
		try {
			await enable.mutateAsync(surface);
			return true;
		} catch {
			// The mutation exposes the error.
			return false;
		}
	}

	/** Opens the page; false when a blocker kept the user where they were. */
	async function go(target: PageTarget) {
		if (router.state.location.pathname === target.to) {
			// Some pages change the hash behind the router, so a same-page open writes the URL itself.
			// The popstate makes the router and the page's form re-read it.
			const url = new URL(window.location.href);
			for (const [name, value] of Object.entries(target.search ?? {})) {
				url.searchParams.set(name, value);
			}
			url.hash = target.hash ?? '';
			if (url.href !== window.location.href) {
				History.prototype.pushState.call(window.history, window.history.state, '', url);
			}
			window.dispatchEvent(new PopStateEvent('popstate', { state: window.history.state }));
			return true;
		}
		await navigate(target);
		return router.state.location.pathname === target.to;
	}

	async function open(surface: Flow['surface'], target: PageTarget) {
		if (await ensureSurface(surface)) await go(target);
	}

	return { enable, ensureSurface, go, open };
}

export function stepTarget(step: FlowStep) {
	return { to: step.to, hash: step.hash, search: step.search };
}

/**
 * The chosen goal, its progress from the live config, and actions to start or end one.
 * The config loads only while a goal is active or `loadConfig` is set.
 */
export function useFlow(loadConfig = false) {
	const raw = useSyncExternalStore(subscribe, () => localStorage.getItem(storageKey));
	const stored = useMemo(() => parseFlow(raw), [raw]);
	const finishedNow = useSyncExternalStore(subscribe, () => finished);
	const pathname = useRouterState({ select: state => state.location.pathname });
	const finishedHere = finishedNow?.path === pathname ? finishedNow : null;
	// Goals need a writable config, so dump and read-only modes hide them.
	const mode = useConfigDumpMode();
	const runtime = useRuntimeInfo();
	const available = Boolean(
		mode.data?.mode === 'local' && runtime.data && runtime.data.ui.configStoreMode !== 'readOnly'
	);
	const config = useFlowConfig(
		available && (loadConfig || Boolean(stored) || Boolean(finishedHere)),
		Boolean(runtime.data?.config?.binds)
	);
	const { enable, ensureSurface, go, open } = useOpenPage();
	const flow = available
		? flows.find(item => item.id === (stored?.id ?? finishedHere?.id))
		: undefined;
	// Unset until the config loads, so a reload doesn't flash an earlier step.
	const progress = stored
		? flow && config && flowProgress(flow, config, stored.visited)
		: flow && { done: flow.steps.map(() => true), next: -1 };

	// Opening the next step's page marks it done when the config can't tell; the last step ends the goal.
	useEffect(() => {
		if (finished?.path === pathname) finished.seen = true;
		else if (finished?.seen) finished = null;
		const active = flows.find(item => item.id === stored?.id);
		if (!stored || !active || !config) return;
		const step = active.steps[flowProgress(active, config, stored.visited).next];
		const visited =
			step?.to === pathname && stepCheck(step, config) === undefined
				? [...stored.visited, pathname]
				: stored.visited;
		if (flowProgress(active, config, visited).next === -1) {
			finished = { id: active.id, path: pathname, seen: true };
			saveFlow(null);
		} else if (visited !== stored.visited) {
			saveFlow({ ...stored, visited });
		}
	}, [stored, config, pathname]);

	async function start(next: Flow) {
		const first = flowProgress(next, config, []).next;
		// A goal that is already done shows as done on its first page, with no form open.
		const target = first === -1 ? { to: next.steps[0].to } : stepTarget(next.steps[first]);
		if (!(await ensureSurface(next.surface)) || !(await go(target))) return;
		finished = first === -1 ? { id: next.id, path: target.to, seen: true } : null;
		saveFlow(first === -1 ? null : { id: next.id, visited: [] });
	}

	function end() {
		finished = null;
		saveFlow(null);
	}

	return { flow, progress, config, enable, go, open, start, end };
}

/** The "What do you want to do?" goals on Home: a full section, or a compact row. */
export function FlowMenu(props: { compact: boolean; flow: ReturnType<typeof useFlow> }) {
	const { config, enable, start } = props.flow;
	if (props.compact) {
		return (
			<section className="flow-menu compact" aria-label="What do you want to do?">
				<strong>What do you want to do?</strong>
				{flows.map(flow => {
					const Icon = flowIcons[flow.id];
					return (
						<Button
							key={flow.id}
							icon={<Icon size={16} />}
							disabled={enable.isPending || !config}
							onClick={() => void start(flow)}
						>
							{flow.title}
						</Button>
					);
				})}
			</section>
		);
	}
	return (
		<section className="flow-menu" aria-label="What do you want to do?">
			<h2>What do you want to do?</h2>
			<div className="flow-card-grid">
				{flows.map(flow => {
					const Icon = flowIcons[flow.id];
					const { done } = flowProgress(flow, config, []);
					return (
						<Button
							key={flow.id}
							className="flow-card"
							aria-label={flow.title}
							aria-describedby={`flow-${flow.id}-description flow-${flow.id}-steps`}
							disabled={enable.isPending || !config}
							onClick={() => void start(flow)}
						>
							<span className="flow-card-title">
								<Icon size={18} />
								<strong>{flow.title}</strong>
							</span>
							<span id={`flow-${flow.id}-description`} className="flow-card-description">
								{flow.description}
							</span>
							<span id={`flow-${flow.id}-steps`} className="flow-card-steps">
								{flow.steps.map((step, index) => (
									<span key={step.label} className={done[index] ? 'done' : undefined}>
										{done[index] ? <Check size={12} aria-label="Done" /> : null}
										{step.label}
									</span>
								))}
							</span>
						</Button>
					);
				})}
			</div>
		</section>
	);
}

/** Why a goal could not start. */
export function FlowStartError(props: { error: Error | null }) {
	if (!props.error) return null;
	return (
		<span className="flow-menu-error" role="alert" title={props.error.message}>
			<CircleAlert size={14} />
			<span>{`Could not start the goal: ${props.error.message}`}</span>
		</span>
	);
}

/** Header button that opens the same goals as a dropdown. */
export function FlowMenuButton() {
	const [open, setOpen] = useState(false);
	const { config, enable, start } = useFlow(open);
	return (
		<>
			<FlowStartError error={enable.error} />
			<Dropdown
				transitionName=""
				trigger={['click']}
				onOpenChange={setOpen}
				disabled={enable.isPending}
				menu={{
					// Items wait for the config, so a goal starts at its first open step.
					items: flows.map(flow => {
						const Icon = flowIcons[flow.id];
						return {
							key: flow.id,
							icon: <Icon size={16} />,
							label: flow.title,
							disabled: !config
						};
					}),
					onClick: ({ key }) => {
						const flow = flows.find(item => item.id === key);
						enable.reset();
						if (flow) void start(flow);
					}
				}}
			>
				<Button className="flow-menu-trigger" aria-label="Goals: what do you want to do?">
					<Compass size={16} />
					<span>Goals</span>
					<ChevronDown size={14} />
				</Button>
			</Dropdown>
		</>
	);
}
