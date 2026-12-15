import { useMutation, useQueryClient } from '@tanstack/react-query';
import { useNavigate, useRouter, useRouterState } from '@tanstack/react-router';
import { Button, Switch } from 'antd';
import {
	Activity,
	BarChart3,
	Bot,
	Check,
	CircleAlert,
	createLucideIcon,
	Fingerprint,
	KeyRound,
	type LucideIcon,
	Network,
	ScrollText,
	Server,
	Shield,
	SlidersHorizontal,
	Users
} from 'lucide-react';
import { useEffect, useId, useMemo, useRef, useSyncExternalStore } from 'react';

import { getRuntimeInfo } from '@/api/runtimeApi';
import { Tooltip, useDismissiblePopover } from '@/components/Primitives';
import { keyHintMetadata } from '@/credentialDisplay';
import {
	type Flow,
	type FlowConfig,
	type FlowStep,
	flowComplete,
	flowProgress,
	flowStages,
	flows,
	shownFlows,
	stepCheck,
	stepVisitable,
	suggestedFlows
} from '@/flows';
import {
	useConfigDumpMode,
	useConfigResourcesByKind,
	useEnableSurface,
	useRawGatewayConfig,
	useRuntimeInfo
} from '@/hooks';
import { mcpTargetEndpoints, splitMcpResourceId } from '@/mcp';
import { trafficStats } from '@/traffic';
import type { GatewayConfig, LlmModel } from '@/types';

/** The icon for goals, wherever they show. */
// A bullseye with an arrow in it, so goals read as targets even at 14px.
export const GoalsIcon = createLucideIcon('target-arrow', [
	['circle', { cx: '12', cy: '12', r: '1', key: 'dot' }],
	['path', { d: 'M12 7a5 5 0 1 0 5 5', key: 'inner' }],
	['path', { d: 'M13 3.055a9 9 0 1 0 7.941 7.945', key: 'outer' }],
	['path', { d: 'M15 6v3h3l3-3h-3V3z', key: 'fletch' }],
	['path', { d: 'm15 9-3 3', key: 'shaft' }]
]);

// Icons match the sidebar entry each goal starts on.
export const flowIcons: Record<string, LucideIcon> = {
	model: Bot,
	secure: Shield,
	identity: Fingerprint,
	mcp: Server,
	traffic: Network,
	users: KeyRound,
	teams: Users,
	overrides: SlidersHorizontal,
	monitor: BarChart3,
	guardrailLogs: ScrollText,
	debug: Activity
};

// The MCP Policies step is about who can call which tools.
const mcpAccessPolicies = ['mcpAuthorization', 'authorization'];
// Search params that open a drawer on the pages goals visit.
const drawerParams = ['key', 'server', 'guard'];
// Model fields that change a gateway-wide policy for one model.
const modelPolicyFields = [
	'defaults',
	'overrides',
	'authorization',
	'promptCaching',
	'health',
	'requestHeaders',
	'responseHeaders'
] as const;

const flowKey = 'agentgateway.flow';
const finishedKey = 'agentgateway.goals.finished';
const suggestionsKey = 'agentgateway.suggestions';
const listeners = new Set<() => void>();
// A finished goal stays on its last page until the user leaves it, or goes anywhere else first.
let finished: { id: string; path: string; from: string; seen: boolean } | null = null;
let panelOpen = false;
// The button that opened the panel gets focus back when it closes.
let panelOpener: HTMLElement | null = null;

type StoredFlow = { id: string; visited: string[] };

function subscribe(listener: () => void) {
	listeners.add(listener);
	window.addEventListener('storage', listener);
	return () => {
		listeners.delete(listener);
		window.removeEventListener('storage', listener);
	};
}

function notify() {
	for (const listener of listeners) listener();
}

function store(key: string, value: string | null) {
	if (value === null) localStorage.removeItem(key);
	else localStorage.setItem(key, value);
	notify();
}

function saveFlow(value: StoredFlow | null) {
	store(flowKey, value ? JSON.stringify(value) : null);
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

function parseFinished(raw: string | null): string[] {
	try {
		const value = raw ? JSON.parse(raw) : [];
		return Array.isArray(value) ? value.filter(id => typeof id === 'string') : [];
	} catch {
		return [];
	}
}

function markFinished(id: string) {
	const ids = parseFinished(localStorage.getItem(finishedKey));
	if (!ids.includes(id)) store(finishedKey, JSON.stringify([...ids, id]));
}

/** Whether pages suggest next steps and goals; the goals stay in the header either way. */
export function useSuggestions() {
	const hidden = useSyncExternalStore(subscribe, () => localStorage.getItem(suggestionsKey));
	return [
		hidden !== 'hidden',
		(show: boolean) => store(suggestionsKey, show ? null : 'hidden')
	] as const;
}

/** Opens the goals panel in the header. */
export function openGoals(opener?: HTMLElement) {
	panelOpener = opener ?? null;
	panelOpen = true;
	notify();
}

function setGoalsOpen(open: boolean) {
	panelOpen = open;
	notify();
}

function useFlowConfig(
	enabled: boolean,
	binds: boolean,
	database: boolean
): FlowConfig | undefined {
	const options = { enabled };
	const models = useConfigResourcesByKind('llm.model', options);
	const virtualModels = useConfigResourcesByKind('llm.virtualModel', options);
	const apiKeys = useConfigResourcesByKind('llm.apiKey', options);
	const llmPolicies = useConfigResourcesByKind('llm.policy', options);
	const mcpTargets = useConfigResourcesByKind('mcp.target', options);
	const mcpPolicies = useConfigResourcesByKind('mcp.policy', options);
	const routes = useConfigResourcesByKind('traffic.route', options);
	const tcpRoutes = useConfigResourcesByKind('traffic.tcpRoute', options);
	const frontendPolicies = useConfigResourcesByKind('frontend.policy', options);
	// Binds keep their routes on listeners in the config file.
	const raw = useRawGatewayConfig({ enabled: enabled && binds });
	const loading =
		!enabled ||
		(binds && raw.isLoading) ||
		[
			models,
			virtualModels,
			apiKeys,
			llmPolicies,
			mcpTargets,
			mcpPolicies,
			routes,
			tcpRoutes,
			frontendPolicies
		].some(query => query.isLoading);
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
	const keys = apiKeys.data?.resources.map(resource => resource.value) ?? [];
	const config: FlowConfig | undefined = loading
		? undefined
		: {
				// A hidden list may hold models, so a count of 0 is unknown.
				models: (count =>
					count === 0 && (unread(models) || unread(virtualModels)) ? undefined : count)(
					(models.data?.resources.length ?? 0) + (virtualModels.data?.resources.length ?? 0)
				),
				database,
				modelPolicies: readable(
					models,
					() =>
						(models.data?.resources ?? []).filter(resource => hasModelPolicy(resource.value)).length
				),
				apiKeys: readable(apiKeys, () => keys.length),
				taggedKeys: readable(
					apiKeys,
					() => keys.filter(key => hasOwnMetadata(key.metadata)).length
				),
				budgetKeys: readable(apiKeys, () => keys.filter(key => key.budgets?.length).length),
				modelLimitedKeys: readable(
					apiKeys,
					() => keys.filter(key => key.allowedModels && !key.allowedModels.includes('*')).length
				),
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
						listenerRoutes,
				frontendPolicies: readable(frontendPolicies, () =>
					(frontendPolicies.data?.resources ?? []).filter(r => r.value).map(r => r.id)
				)
			};
	// Keyed on the values, so the visit effect reruns only when a count changes.
	const key = JSON.stringify(config);
	return useMemo(() => (key === undefined ? undefined : (JSON.parse(key) as FlowConfig)), [key]);
}

function hasModelPolicy(model: LlmModel) {
	return modelPolicyFields.some(field => {
		const value = model[field];
		return value !== undefined && value !== null && !isEmptyObject(value);
	});
}

function isEmptyObject(value: unknown) {
	return typeof value === 'object' && !Array.isArray(value) && !Object.keys(value ?? {}).length;
}

// Metadata other than the key's name and the gateway's own fields, such as a team.
function hasOwnMetadata(metadata: unknown) {
	if (!metadata || typeof metadata !== 'object') return false;
	return Object.keys(metadata).some(
		key => key !== 'name' && key !== keyHintMetadata && !key.startsWith('agentgateway.dev/')
	);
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
			if (!surface) return;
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

	/** Opens the page; a page's unsaved-changes prompt may keep the user where they are. */
	function go(target: PageTarget) {
		if (router.state.location.pathname === target.to) {
			// Some pages change the hash behind the router, so a same-page open rewrites the URL in place.
			// The popstate makes the router and the page's form re-read it.
			const url = new URL(window.location.href);
			// Other params stay; an open drawer the target doesn't ask for closes.
			for (const name of drawerParams) url.searchParams.delete(name);
			for (const [name, value] of Object.entries(target.search ?? {})) {
				url.searchParams.set(name, value);
			}
			url.hash = target.hash ?? '';
			if (url.href !== window.location.href) {
				History.prototype.replaceState.call(window.history, window.history.state, '', url);
			}
			window.dispatchEvent(new PopStateEvent('popstate', { state: window.history.state }));
			return;
		}
		// Not awaited: a cancelled prompt never settles the router's promise.
		void navigate(target);
	}

	async function open(surface: Flow['surface'], target: PageTarget) {
		if (await ensureSurface(surface)) go(target);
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
	const raw = useSyncExternalStore(subscribe, () => localStorage.getItem(flowKey));
	const stored = useMemo(() => parseFlow(raw), [raw]);
	const finishedRaw = useSyncExternalStore(subscribe, () => localStorage.getItem(finishedKey));
	const finishedIds = useMemo(() => parseFinished(finishedRaw), [finishedRaw]);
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
		Boolean(runtime.data?.config?.binds),
		Boolean(runtime.data?.config?.database)
	);
	const { enable, ensureSurface, go, open } = useOpenPage();
	// A goal finished on this page shows here, while any other active goal stays saved.
	const flow = available
		? flows.find(item => item.id === (finishedHere?.id ?? stored?.id))
		: undefined;
	// Unset until the config loads, so a reload doesn't flash an earlier step.
	const progress = !flow
		? undefined
		: finishedHere
			? { done: flow.steps.map(() => true), next: -1 }
			: config && stored && flowProgress(flow, config, stored.visited);

	// Opening the next step's page marks it done when the config can't tell; the last step ends the goal.
	useEffect(() => {
		if (finished?.path === pathname) finished.seen = true;
		else if (finished && (finished.seen || pathname !== finished.from)) finished = null;
		const active = flows.find(item => item.id === stored?.id);
		if (!stored || !active || !config) return;
		const step = active.steps[flowProgress(active, config, stored.visited).next];
		const visited =
			step?.to === pathname &&
			stepCheck(step, config) === undefined &&
			stepVisitable(active, step, config) &&
			!stored.visited.includes(pathname)
				? [...stored.visited, pathname]
				: stored.visited;
		if (flowProgress(active, config, visited).next === -1) {
			finished = { id: active.id, path: pathname, from: pathname, seen: true };
			markFinished(active.id);
			saveFlow(null);
		} else if (visited !== stored.visited) {
			saveFlow({ ...stored, visited });
		}
	}, [stored, config, pathname]);

	async function start(next: Flow) {
		// Starting the active goal again resumes it.
		const visited = stored?.id === next.id ? stored.visited : [];
		// A goal done before, but not the active one, opens as done.
		const first =
			stored?.id !== next.id && complete(next) ? -1 : flowProgress(next, config, visited).next;
		// A goal that is already done shows as done on its first page, with no form open.
		const target = first === -1 ? { to: next.steps[0].to } : stepTarget(next.steps[first]);
		if (!(await ensureSurface(next.surface))) return;
		// Saved before the page opens, so a cancelled unsaved-changes prompt leaves the goal chosen.
		if (first === -1) {
			finished = { id: next.id, path: target.to, from: pathname, seen: false };
			markFinished(next.id);
			// A done goal leaves another active goal as it was.
			if (stored?.id === next.id) saveFlow(null);
			else notify();
		} else {
			finished = null;
			saveFlow({ id: next.id, visited });
		}
		go(target);
	}

	/** Dismisses the banner's goal: a finished one on this page, else the active one. */
	function end() {
		if (finishedHere) {
			finished = null;
			notify();
			return;
		}
		saveFlow(null);
	}

	// Goals this gateway can do; before the config loads, the runtime says if there's a database.
	const shown = shownFlows(config, config?.database ?? Boolean(runtime.data?.config?.database));

	/** Whether the goal is complete in the live config. */
	function complete(item: Flow) {
		return flowComplete(item, config, finishedIds.includes(item.id));
	}

	return {
		flow,
		progress,
		config,
		active: stored?.id,
		available,
		shown,
		complete,
		suggested: (exclude?: string) =>
			suggestedFlows(config, finishedIds, exclude).filter(item => item.id !== stored?.id),
		enable,
		go,
		open,
		start,
		end
	};
}

/** The goals on Home: cards by stage on first run, or a row of suggestions. */
export function FlowMenu(props: { compact: boolean; flow: ReturnType<typeof useFlow> }) {
	const { config, enable, start, complete, suggested, shown } = props.flow;
	if (props.compact) {
		// Goals wait for the config, so done ones never flash in; the row keeps its height.
		const next = config ? suggested().slice(0, 3) : [];
		return (
			<section className="flow-menu compact" aria-label="Up next">
				<strong>
					<GoalsIcon size={16} aria-hidden="true" />
					Up next
				</strong>
				{next.map(flow => {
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
				<ViewGoalsButton />
			</section>
		);
	}
	return (
		<section className="flow-menu" aria-label="What do you want to do?">
			<h2>What do you want to do?</h2>
			{flowStages.map(stage => (
				<div key={stage.id} className="flow-stage">
					<h3>{stage.title}</h3>
					<div className="flow-card-grid">
						{shown
							.filter(flow => flow.stage === stage.id)
							.map(flow => {
								const Icon = flowIcons[flow.id];
								const isComplete = complete(flow);
								const { done } = isComplete
									? { done: flow.steps.map(() => true) }
									: flowProgress(flow, config, []);
								return (
									<Button
										key={flow.id}
										className={isComplete ? 'flow-card complete' : 'flow-card'}
										aria-label={flow.title}
										aria-describedby={`${isComplete ? `flow-${flow.id}-state ` : ''}flow-${flow.id}-description flow-${flow.id}-steps`}
										disabled={enable.isPending || !config}
										onClick={() => void start(flow)}
									>
										<span className="flow-card-title">
											<Icon size={18} />
											<strong>{flow.title}</strong>
											{isComplete ? (
												<span id={`flow-${flow.id}-state`} className="flow-done-tag">
													Done
												</span>
											) : null}
										</span>
										<span id={`flow-${flow.id}-description`} className="flow-card-description">
											{flow.description}
										</span>
										<FlowSteps id={`flow-${flow.id}-steps`} flow={flow} done={done} />
									</Button>
								);
							})}
					</div>
				</div>
			))}
		</section>
	);
}

function FlowSteps(props: { id?: string; flow: Flow; done: boolean[] }) {
	return (
		<span id={props.id} className="flow-card-steps">
			{props.flow.steps.map((step, index) => (
				<span key={step.label} className={props.done[index] ? 'done' : undefined}>
					{props.done[index] ? <Check size={12} role="img" aria-label="Done" /> : null}
					{step.label}
				</span>
			))}
		</span>
	);
}

/** Opens the goals panel; it carries the goals icon so suggestions point back to it. */
export function ViewGoalsButton() {
	const ref = useRef<HTMLButtonElement>(null);
	// Expanded only when this button opened the panel.
	const open = useSyncExternalStore(
		subscribe,
		() => panelOpen && panelOpener !== null && panelOpener === ref.current
	);
	return (
		<Button
			ref={ref}
			className="view-goals-button"
			size="small"
			type="text"
			aria-expanded={open}
			aria-controls={open ? 'goals-panel' : undefined}
			icon={<GoalsIcon size={14} />}
			// The panel's outside-click close would run first, so this button toggles it itself.
			onPointerDown={event => {
				if (open) event.stopPropagation();
			}}
			onClick={event => (open ? setGoalsOpen(false) : openGoals(event.currentTarget))}
		>
			View goals
		</Button>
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

/** Header button that opens every goal by stage, and the suggestions setting. */
export function GoalsButton() {
	const open = useSyncExternalStore(subscribe, () => panelOpen);
	const trigger = useRef<HTMLButtonElement>(null);
	const ref = useDismissiblePopover<HTMLDivElement>(open, () => {
		setGoalsOpen(false);
		(panelOpener?.isConnected ? panelOpener : trigger.current)?.focus({ preventScroll: true });
	});
	// The config loads up front, so the goals are ready when the panel opens.
	const flow = useFlow(true);
	const { config, enable, start, active, complete, shown } = flow;
	const [showSuggestions, setShowSuggestions] = useSuggestions();
	const switchId = useId();

	// Leaving the page closes the panel and clears a failed start, as a started goal does.
	const pathname = useRouterState({ select: state => state.location.pathname });
	const resetEnable = enable.reset;
	useEffect(() => {
		if (!pathname) return;
		setGoalsOpen(false);
		resetEnable();
	}, [pathname, resetEnable]);
	// Opened from a page banner, focus moves into the panel so keyboard users can pick a goal.
	useEffect(() => {
		if (open && panelOpener) {
			ref.current?.querySelector<HTMLElement>('.goal-row:not(:disabled)')?.focus();
		}
	}, [open, ref]);

	return (
		<div className="goals-menu" ref={ref}>
			<FlowStartError error={enable.error} />
			<Tooltip content={open ? null : 'Goals'} side="bottom">
				<Button
					ref={trigger}
					className="goals-trigger"
					aria-label="Goals"
					aria-expanded={open}
					aria-controls={open ? 'goals-panel' : undefined}
					icon={<GoalsIcon size={18} />}
					onClick={() => {
						enable.reset();
						if (open) setGoalsOpen(false);
						else openGoals();
					}}
				/>
			</Tooltip>
			{open ? (
				<section id="goals-panel" className="goals-panel" aria-label="Goals">
					<header className="goals-panel-header">
						<GoalsIcon size={16} aria-hidden="true" />
						<strong>Goals</strong>
					</header>
					<div className="goals-panel-list">
						{flowStages.map(stage => (
							<div key={stage.id} className="goals-stage">
								<h3>{stage.title}</h3>
								{shown
									.filter(item => item.stage === stage.id)
									.map(item => {
										const Icon = flowIcons[item.id];
										const isComplete = complete(item);
										return (
											<Button
												key={item.id}
												type="text"
												className="goal-row"
												aria-label={item.title}
												aria-describedby={`${active === item.id || isComplete ? `goal-${item.id}-state ` : ''}goal-${item.id}-description`}
												disabled={enable.isPending || !config}
												onClick={() => {
													trigger.current?.focus();
													setGoalsOpen(false);
													void start(item);
												}}
											>
												<Icon size={16} aria-hidden="true" />
												<span className="goal-row-text">
													<strong>{item.title}</strong>
													<span id={`goal-${item.id}-description`}>{item.description}</span>
												</span>
												{active === item.id ? (
													<span id={`goal-${item.id}-state`} className="goal-row-state">
														In progress
													</span>
												) : isComplete ? (
													<span id={`goal-${item.id}-state`} className="goal-row-state done">
														<Check size={12} aria-hidden="true" />
														Done
													</span>
												) : null}
											</Button>
										);
									})}
							</div>
						))}
					</div>
					<footer className="goals-panel-footer">
						<label htmlFor={switchId}>
							<strong>Show suggestions</strong>
							<span>Next steps after you save, and goal banners.</span>
						</label>
						<Switch
							id={switchId}
							size="small"
							checked={showSuggestions}
							onChange={setShowSuggestions}
						/>
					</footer>
				</section>
			) : null}
		</div>
	);
}
