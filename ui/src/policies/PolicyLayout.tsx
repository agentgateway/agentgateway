import { Button } from 'antd';
import { Check, ChevronDown, ChevronRight } from 'lucide-react';
import { type ReactNode, useRef, useState } from 'react';

import { RevealFields, StepFields } from '@/components/Primitives';

export function PolicySection(props: {
	icon: ReactNode;
	title: string;
	description?: string;
	compact?: boolean;
	children: ReactNode;
}) {
	return (
		<section className={props.compact ? 'policy-form-section compact' : 'policy-form-section'}>
			<div className="policy-form-section-header">
				<span className="policy-form-section-icon">{props.icon}</span>
				<div>
					<h4>{props.title}</h4>
					{props.description ? <p>{props.description}</p> : null}
				</div>
			</div>
			<div className="policy-form-section-body">{props.children}</div>
		</section>
	);
}

export function CollapsiblePolicySection(props: {
	icon: ReactNode;
	title: string;
	description?: string;
	children: ReactNode;
	defaultOpen?: boolean;
	keepMounted?: boolean;
	summary?: ReactNode;
	className?: string;
	bodyClassName?: string;
}) {
	const [open, setOpen] = useState(Boolean(props.defaultOpen));
	return (
		<section
			className={['policy-form-section transform-section', open && 'open', props.className]
				.filter(Boolean)
				.join(' ')}
		>
			<Button
				className="policy-form-section-header transform-section-toggle"
				type="text"
				aria-expanded={open}
				onClick={() => setOpen(current => !current)}
			>
				<span className="policy-form-section-icon">{props.icon}</span>
				<div>
					<h4>{props.title}</h4>
					{props.description ? <p>{props.description}</p> : null}
				</div>
				{props.summary != null ? (
					<span className="policy-form-section-summary">{props.summary}</span>
				) : null}
				{open ? <ChevronDown size={17} /> : <ChevronRight size={17} />}
			</Button>
			{open || props.keepMounted ? (
				<div
					hidden={!open}
					className={
						props.bodyClassName
							? `policy-form-section-body ${props.bodyClassName}`
							: 'policy-form-section-body'
					}
				>
					<RevealFields onReveal={() => setOpen(true)}>{props.children}</RevealFields>
				</div>
			) : null}
		</section>
	);
}

export function AdvancedSettingRow(props: {
	icon: ReactNode;
	title: ReactNode;
	description: string;
	action: ReactNode;
	className?: string;
}) {
	return (
		<section
			className={
				props.className ? `advanced-setting-row ${props.className}` : 'advanced-setting-row'
			}
		>
			<span className="policy-form-section-icon compact">{props.icon}</span>
			<div className="advanced-setting-copy">
				<strong>{props.title}</strong>
				<small>{props.description}</small>
			</div>
			{props.action}
		</section>
	);
}

export function AdvancedSettingPanel(props: {
	icon: ReactNode;
	title: ReactNode;
	description: string;
	action: ReactNode;
	children: ReactNode;
	className?: string;
}) {
	return (
		<section
			className={
				props.className ? `advanced-setting-panel ${props.className}` : 'advanced-setting-panel'
			}
		>
			<div className="advanced-setting-header">
				<span className="policy-form-section-icon compact">{props.icon}</span>
				<div className="advanced-setting-copy">
					<strong>{props.title}</strong>
					<small>{props.description}</small>
				</div>
				{props.action}
			</div>
			{props.children}
		</section>
	);
}

export function PolicySteps(props: {
	active: number | null;
	onChange: (index: number | null) => void;
	steps: {
		title: string;
		summary?: string;
		content: ReactNode;
		validate?: () => boolean;
		// Pickers advance on selection and supply their own completion state.
		selected?: boolean;
	}[];
}) {
	const [completed, setCompleted] = useState<number[]>([]);
	const headers = useRef<(HTMLButtonElement | null)[]>([]);
	function advance(index: number) {
		const next = index + 1 < props.steps.length ? index + 1 : null;
		setCompleted(current => [...current.filter(n => n < index), index]);
		props.onChange(next);
		requestAnimationFrame(() => headers.current[next ?? index]?.focus());
	}
	return (
		<div className="policy-steps">
			{props.steps.map(({ title, summary, content, validate, selected }, index) => {
				const open = props.active === index;
				const done = !open && (selected ?? completed.includes(index));
				return (
					<section
						key={title}
						aria-label={title}
						className={open ? 'model-step open' : 'model-step'}
					>
						<button
							type="button"
							className="model-step-header model-advanced-toggle"
							aria-expanded={open}
							ref={el => {
								headers.current[index] = el;
							}}
							onClick={() => {
								if (!open) setCompleted(current => current.filter(n => n < index));
								props.onChange(open ? null : index);
							}}
						>
							<span
								className={done ? 'model-step-number done' : 'model-step-number'}
								aria-hidden="true"
							>
								{done ? <Check size={14} /> : index + 1}
							</span>
							<strong>{title}</strong>
							{done && <span className="visually-hidden">Completed</span>}
							{!open && summary && <span className="model-step-summary">{summary}</span>}
							{open ? <ChevronDown size={16} /> : <ChevronRight size={16} />}
						</button>

						<div hidden={!open} className="model-step-body policy-form-section-body">
							<RevealFields
								onReveal={() => {
									if (!open) props.onChange(index);
								}}
							>
								{selected === undefined ? (
									<StepFields
										last={index === props.steps.length - 1}
										onComplete={() => {
											if (!validate || validate()) advance(index);
										}}
									>
										{content}
									</StepFields>
								) : (
									content
								)}
							</RevealFields>
						</div>
					</section>
				);
			})}
		</div>
	);
}
