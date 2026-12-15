import { Button } from 'antd';
import { Check, ChevronDown, ChevronRight, SlidersHorizontal } from 'lucide-react';
import { type ReactNode, useState } from 'react';

import { RevealFields } from '@/components/Primitives';

export function SetupStep(props: {
	number: number;
	keepMounted?: boolean;
	title: string;
	open: boolean;
	done: boolean;
	locked?: boolean;
	summary?: ReactNode;
	onOpen: () => void;
	children: ReactNode;
}) {
	const folded = !props.open && props.done;
	return (
		<section className={['model-step', props.open ? 'open' : null].filter(Boolean).join(' ')}>
			<div className="model-step-header">
				<span className={['model-step-number', folded ? 'done' : null].filter(Boolean).join(' ')}>
					{folded ? <Check size={14} /> : props.number}
				</span>
				<h3>{props.title}</h3>
				{folded ? <span className="model-step-summary">{props.summary}</span> : null}
				{folded && !props.locked ? (
					<Button size="small" onClick={props.onOpen}>
						Edit
					</Button>
				) : null}
			</div>
			{props.open || props.keepMounted ? (
				<div hidden={!props.open} className="model-step-body">
					<RevealFields
						onReveal={() => {
							if (!props.open) props.onOpen();
						}}
					>
						{props.children}
					</RevealFields>
				</div>
			) : null}
		</section>
	);
}

export function AdvancedStep({ children }: { children: ReactNode }) {
	const [advancedOpen, setAdvancedOpen] = useState(false);
	return (
		<section className={advancedOpen ? 'model-step open' : 'model-step'}>
			<button
				type="button"
				className="model-step-header model-advanced-toggle"
				aria-expanded={advancedOpen}
				onClick={() => setAdvancedOpen(open => !open)}
			>
				<span className="model-step-number">
					<SlidersHorizontal size={14} />
				</span>
				<strong>Advanced</strong>
				{advancedOpen ? <ChevronDown size={17} /> : <ChevronRight size={17} />}
			</button>
			{advancedOpen ? <div className="model-step-body">{children}</div> : null}
		</section>
	);
}
