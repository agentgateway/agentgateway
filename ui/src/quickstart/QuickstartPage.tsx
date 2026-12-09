import { useNavigate, useSearch } from '@tanstack/react-router';
import { Button, Dropdown } from 'antd';
import { BookOpen, Check, MoreHorizontal, Rocket, RotateCcw } from 'lucide-react';
import { useEffect, useState } from 'react';

import { ConfirmDialog, StatusBanner } from '@/components/Primitives';
import { FlowPicker } from '@/quickstart/FlowPicker';
import { docsUrl, flows, steps } from '@/quickstart/flows';
import { StepView } from '@/quickstart/StepView';
import {
	type FlowId,
	flowSteps,
	isFlowId,
	moveTo,
	resolveStep,
	type StepId
} from '@/quickstart/state';
import { resetQuickstart, updateQuickstart, useQuickstartState } from '@/quickstart/store';
import { useQuickstartGateway } from '@/quickstart/useQuickstartGateway';
import '@/styles/quickstart.css';

export type QuickstartSearch = { flow?: string; step?: string };

export function validateQuickstartSearch(search: Record<string, unknown>): QuickstartSearch {
	return {
		flow: typeof search.flow === 'string' ? search.flow : undefined,
		step: typeof search.step === 'string' ? search.step : undefined
	};
}

export function QuickstartPage() {
	const search = useSearch({ strict: false }) as QuickstartSearch;
	const navigate = useNavigate();
	const state = useQuickstartState();
	const gateway = useQuickstartGateway(state);
	const [confirmReset, setConfirmReset] = useState(false);
	const flow = isFlowId(search.flow) ? search.flow : undefined;
	const step = flow ? resolveStep(state, flow, search.step) : undefined;

	// The URL wins; a step past the furthest one reached falls back to it.
	useEffect(() => {
		if (!flow || !step) return;
		if (search.step !== step) {
			void navigate({ to: '/quickstart', search: { flow, step }, replace: true });
		}
		const progress = state.flows[flow];
		if (progress?.step !== step || state.activeFlow !== flow) {
			updateQuickstart(current => moveTo(current, flow, step));
		}
	}, [flow, step, search.step, navigate, state.flows, state.activeFlow]);

	function go(nextFlow: FlowId, nextStep?: StepId) {
		const target = nextStep ?? resolveStep(state, nextFlow);
		updateQuickstart(current => moveTo(current, nextFlow, target));
		void navigate({ to: '/quickstart', search: { flow: nextFlow, step: target } });
	}

	const menu = {
		items: [
			{ key: 'reset', label: 'Start over', icon: <RotateCcw size={16} /> },
			{
				key: 'docs',
				label: (
					<a
						href={docsUrl(flow ? flows[flow].docs[0] : 'documentation/quickstart/llm/')}
						target="_blank"
						rel="noreferrer"
					>
						Docs
					</a>
				),
				icon: <BookOpen size={16} />
			}
		],
		onClick: ({ key }: { key: string }) => {
			if (key === 'reset') setConfirmReset(true);
		}
	};

	return (
		<div className="qs-page">
			<header className="qs-header">
				<div className="qs-title">
					<span className="qs-title-icon">
						<Rocket size={20} />
					</span>
					<div>
						<h2>Quickstart</h2>
						<p>{flow ? flows[flow].title : 'What do you want to build?'}</p>
					</div>
				</div>
				<Dropdown menu={menu} trigger={['click']} transitionName="">
					<Button aria-label="Quickstart menu" icon={<MoreHorizontal size={18} />} />
				</Dropdown>
			</header>

			{gateway.readOnly ? (
				<StatusBanner state="info" title="View only">
					The configuration is read-only, so the Quickstart cannot create anything. You can still
					look around and send requests.
				</StatusBanner>
			) : null}
			{gateway.error ? (
				<StatusBanner state="bad" title="Configuration API unavailable">
					{gateway.error.message}
				</StatusBanner>
			) : null}

			{flow && step ? (
				<>
					<Stepper
						flow={flow}
						step={step}
						furthest={state.flows[flow]?.furthest}
						onSelect={s => go(flow, s)}
					/>
					<StepView
						key={`${flow}:${step}`}
						flow={flow}
						step={step}
						state={state}
						gateway={gateway}
						onBack={() => {
							const index = flowSteps[flow].indexOf(step);
							if (index === 0) void navigate({ to: '/quickstart', search: {} });
							else go(flow, flowSteps[flow][index - 1]);
						}}
						onNext={() => go(flow, flowSteps[flow][flowSteps[flow].indexOf(step) + 1])}
						onOpenFlow={next => go(next)}
					/>
				</>
			) : (
				<FlowPicker state={state} onOpen={go} />
			)}

			{confirmReset ? (
				<ConfirmDialog
					title="Start over?"
					confirmLabel="Start over"
					onCancel={() => setConfirmReset(false)}
					onConfirm={() => {
						resetQuickstart();
						setConfirmReset(false);
						void navigate({ to: '/quickstart', search: {} });
					}}
				>
					This clears your Quickstart progress. Resources on the gateway stay.
				</ConfirmDialog>
			) : null}
		</div>
	);
}

function Stepper(props: {
	flow: FlowId;
	step: StepId;
	furthest?: StepId;
	onSelect: (step: StepId) => void;
}) {
	const list = flowSteps[props.flow];
	const current = list.indexOf(props.step);
	const furthest = Math.max(current, list.indexOf(props.furthest ?? list[0]));
	return (
		<nav className="qs-stepper" aria-label="Quickstart steps">
			<ol>
				{list.map((id, index) => {
					const Icon = steps[id].icon;
					const state =
						index === current
							? 'current'
							: index < furthest
								? 'done'
								: index === furthest
									? 'reached'
									: 'future';
					return (
						<li key={id} className={`qs-step ${state}`}>
							<button
								type="button"
								disabled={index > furthest}
								aria-current={index === current ? 'step' : undefined}
								onClick={() => props.onSelect(id)}
							>
								<span className="qs-step-dot">
									{state === 'done' ? <Check size={14} /> : <Icon size={14} />}
								</span>
								<span className="qs-step-label">{steps[id].title}</span>
							</button>
						</li>
					);
				})}
			</ol>
			<p className="qs-step-compact">
				Step {current + 1} of {list.length} · {steps[props.step].title}
			</p>
		</nav>
	);
}
