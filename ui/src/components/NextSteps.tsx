import { useRouterState } from '@tanstack/react-router';
import { Button } from 'antd';
import {
	Activity,
	BarChart3,
	Bolt,
	BookOpen,
	Bot,
	Cable,
	KeyRound,
	type LucideIcon,
	Play,
	Route,
	ScrollText,
	Server,
	Shield,
	ShieldCheck,
	X
} from 'lucide-react';
import type { ReactNode } from 'react';

import {
	FlowStartError,
	flowIcons,
	stepTarget,
	useFlow,
	useSuggestions,
	ViewGoalsButton
} from '@/components/FlowMenu';
import { ButtonLink, StatusBanner } from '@/components/Primitives';
import type { FlowStep } from '@/flows';
import { useConfigResourcesByKind } from '@/hooks';

// Labels and icons match the sidebar entries they open.
const destinations: Record<
	NextStep | 'addModel',
	{ to: string; label: string; icon: LucideIcon; hash?: string }
> = {
	addModel: { to: '/llm/models', hash: 'add=model', label: 'Add a model', icon: Bot },
	playground: { to: '/llm/playground', label: 'LLM Playground', icon: Play },
	keys: { to: '/llm/keys', label: 'Virtual API Keys', icon: KeyRound },
	clientSetup: { to: '/llm/client-setup', label: 'Client Setup', icon: Cable },
	mcpPlayground: { to: '/mcp/playground', label: 'MCP Playground', icon: Play },
	logs: { to: '/llm/logs', label: 'Logs', icon: ScrollText },
	analytics: { to: '/llm/analytics', label: 'Analytics', icon: BarChart3 }
};

export type NextStep =
	'playground' | 'keys' | 'clientSetup' | 'mcpPlayground' | 'logs' | 'analytics';

// True only when both model lists load empty; a hidden list may hold models.
function useNoModels(enabled: boolean) {
	const models = useConfigResourcesByKind('llm.model', { enabled });
	const virtualModels = useConfigResourcesByKind('llm.virtualModel', { enabled });
	return Boolean(
		models.data &&
			virtualModels.data &&
			!models.data.resources.length &&
			!virtualModels.data.resources.length
	);
}

const stepIcons: Record<string, LucideIcon> = {
	'/llm/models': Bot,
	'/llm/playground': Play,
	'/llm/logs': ScrollText,
	'/llm/guardrails': Shield,
	'/llm/keys': KeyRound,
	'/llm/policies': Bolt,
	'/llm/client-setup': Cable,
	'/llm/analytics': BarChart3,
	'/mcp/servers': Server,
	'/mcp/policies': ShieldCheck,
	'/mcp/playground': Play,
	'/traffic/routes': Route,
	'/settings/observability': Activity
};

/**
 * A save banner that links to the pages that usually come next; an active goal's next step leads.
 * With suggestions off, only the title shows.
 */
export function NextSteps(props: {
	title: string;
	state?: 'ok' | 'info';
	steps: NextStep[];
	docs?: string;
}) {
	const { flow, progress, config, active, available, enable, go, start, end, suggested } =
		useFlow();
	const [showSuggestions] = useSuggestions();
	const pathname = useRouterState({ select: state => state.location.pathname });
	const noModels = useNoModels(showSuggestions && props.steps.includes('playground'));
	if (!showSuggestions) {
		return <StatusBanner role="status" state={props.state ?? 'ok'} title={props.title} />;
	}

	const nextStep = flow && progress && progress.next >= 0 ? flow.steps[progress.next] : undefined;
	const others = props.steps
		// The Playground has nothing to try without a model, so the banner asks for one.
		.map(step => (step === 'playground' && noModels ? 'addModel' : step))
		.filter(step => destinations[step].to !== nextStep?.to);
	const finishedGoal = flow && progress?.next === -1;
	// Two goals to try next; the goals panel lists the rest.
	const nextGoals = finishedGoal ? suggested(flow.id).slice(0, 2) : [];
	const here = nextStep?.to === pathname;
	const hintOnly =
		nextStep && here && !(nextStep.hash || nextStep.search) && nextStep.hint ? nextStep : null;
	const firstGoal = nextGoals[0];
	// The one path forward, at the row's end: the next step, or the first goal after a done one.
	let primary: ReactNode = null;
	if (nextStep && here && (nextStep.hash || nextStep.search)) {
		primary = (
			<Button
				className="next-steps-primary"
				size="small"
				color="primary"
				variant="solid"
				icon={<StepIcon to={nextStep.to} />}
				onClick={() => void go(stepTarget(nextStep))}
			>
				Next: {nextStep.label}
			</Button>
		);
	} else if (nextStep && !here) {
		primary = (
			<ButtonLink
				className="next-steps-primary"
				size="small"
				color="primary"
				variant="solid"
				icon={<StepIcon to={nextStep.to} />}
				{...stepTarget(nextStep)}
			>
				Next: {nextStep.label}
			</ButtonLink>
		);
	} else if (firstGoal) {
		const Icon = flowIcons[firstGoal.id];
		primary = (
			<Button
				className="next-steps-primary"
				size="small"
				color="primary"
				variant="solid"
				icon={<Icon size={14} />}
				disabled={enable.isPending || !config}
				onClick={() => void start(firstGoal)}
			>
				Next: {firstGoal.title}
			</Button>
		);
	}

	return (
		<StatusBanner
			layout="row"
			role="status"
			state={props.state ?? 'ok'}
			title={
				<>
					<span>{props.title}</span>
					{flow && progress ? (
						<span className="next-steps-goal">
							{progress.next < 0
								? nextGoals.length
									? 'Pick another goal'
									: active
										? 'Another goal is in progress'
										: 'All goals done'
								: `Step ${progress.next + 1} of ${flow.steps.length} · ${flow.title}`}
						</span>
					) : null}
				</>
			}
			action={
				flow && progress ? (
					<Button
						className="next-steps-dismiss"
						size="small"
						type="text"
						aria-label="Dismiss goal"
						icon={<X size={14} />}
						onClick={end}
					/>
				) : null
			}
		>
			<FlowStartError error={enable.error} />
			<div className="next-steps">
				{!primary && (hintOnly || others.length) ? (
					<span className="next-steps-label">Next</span>
				) : null}
				{hintOnly ? (
					// Nothing to open on this page, so the hint says what to do.
					<span className="next-steps-hint">
						<strong>{hintOnly.label}</strong> {hintOnly.hint}
					</span>
				) : null}
				{nextStep?.to === pathname && nextStep.hint && (nextStep.hash || nextStep.search) ? (
					<span className="next-steps-hint">{nextStep.hint}</span>
				) : null}
				{/* With a primary next step, the other options are links. */}
				{nextGoals.slice(1).map(item => {
					const Icon = flowIcons[item.id];
					return (
						<Button
							key={item.id}
							size="small"
							type="link"
							icon={<Icon size={14} />}
							disabled={enable.isPending || !config}
							onClick={() => void start(item)}
						>
							{item.title}
						</Button>
					);
				})}
				{others.map(step => {
					const { to, label, icon: Icon, hash } = destinations[step];
					return (
						<ButtonLink
							key={step}
							size="small"
							color={primary ? 'primary' : 'default'}
							variant={primary ? 'link' : 'outlined'}
							icon={<Icon size={14} />}
							to={to}
							hash={hash}
						>
							{label}
						</ButtonLink>
					);
				})}
				<span className="next-steps-end">
					{props.docs ? (
						<Button
							size="small"
							type="link"
							icon={<BookOpen size={14} />}
							href={`https://agentgateway.dev/docs/standalone/latest/${props.docs}`}
							target="_blank"
							rel="noreferrer"
						>
							Docs
						</Button>
					) : null}
					{available ? <ViewGoalsButton /> : null}
					{primary}
				</span>
			</div>
		</StatusBanner>
	);
}

/**
 * A goal's banner on pages without next steps of their own, such as Logs.
 * `saved` titles it after a save, and still shows when no goal is active.
 */
export function FlowBanner(props: { saved?: string }) {
	const { flow, progress } = useFlow();
	const [showSuggestions] = useSuggestions();
	const pathname = useRouterState({ select: state => state.location.pathname });
	// Pages open and close their forms through the URL, which the router tracks.
	const search = useRouterState({ select: state => state.location.searchStr });
	const hash = useRouterState({ select: state => state.location.hash });
	const here = progress ? flow?.steps[progress.next] : undefined;
	// Hidden while the next step's form is open on this page; the form is the guide.
	const hidden = here?.to === pathname && formOpen(here, search, hash);
	if (!showSuggestions || !flow || !progress || hidden) {
		return props.saved ? <StatusBanner role="status" state="ok" title={props.saved} /> : null;
	}
	return (
		<NextSteps
			state={progress.next < 0 || props.saved ? 'ok' : 'info'}
			title={props.saved ?? (progress.next < 0 ? `${flow.title} done` : 'Next step')}
			steps={[]}
		/>
	);
}

// Whether the URL opens the step's form; pages read it from the hash or the search.
function formOpen(step: FlowStep, search: string, hash: string) {
	if (step.hint || !(step.hash || step.search)) return false;
	const params = new URLSearchParams(search);
	return (
		(!step.hash || hash === step.hash) &&
		Object.entries(step.search ?? {}).every(([name, value]) => params.get(name) === value)
	);
}

function StepIcon(props: { to: string }) {
	const Icon = stepIcons[props.to] ?? Play;
	return <Icon size={14} />;
}
