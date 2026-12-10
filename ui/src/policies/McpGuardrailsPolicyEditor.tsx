import { Button, Input, Tag } from 'antd';
import { Braces, Plus, Server, Trash2 } from 'lucide-react';
import { useState } from 'react';

import {
	LostFieldsWarning,
	UnsupportedInForm,
	useMergedEdits,
	useRowKeys
} from '@/components/EditorContracts';
import { EnumSelector } from '@/components/EnumSelector';
import { MiniMonacoEditor } from '@/components/MiniMonacoEditor';
import { EmptyState, Field, FieldGroup, StatusBanner } from '@/components/Primitives';
import type { Processor } from '@/gateway-config';
import { tr } from '@/i18n';
import { KeyValueEditor } from '@/policies/PolicyFormControls';
import { cleanEmpty } from '@/policies/policyUtils';
import type { McpGuardrailsDraft } from '@/policies/types';
import type { SchemaHelp } from '@/schemaHelp';

type Phase = 'off' | 'request' | 'response' | 'full';
type FailureMode = 'failOpen' | 'failClosed';
type Kind = 'remote' | 'expression';
type Action = 'reject' | 'transform';

type ProcessorDraft = {
	kind: Kind;
	methods: Record<string, Phase>;
	host: string;
	failureMode: FailureMode;
	metadata: Record<string, string>;
	condition: string;
	action: Action;
	reject: string;
	transform: string;
	// Fields of a loaded processor the form does not show (e.g. requestHeaders),
	// written back only while it keeps its loaded kind.
	loaded?: { kind: Kind; unmodeled: Record<string, unknown> };
};

const modeledFields = new Set([
	'kind',
	'methods',
	'host',
	'failureMode',
	'metadata',
	'condition',
	'reject',
	'transform'
]);

function getKindOptions() {
	return [
		{
			value: 'remote',
			label: tr('policies.mcpGuardrails.kindRemote'),
			description: tr('policies.mcpGuardrails.kindRemoteDescription')
		},
		{
			value: 'expression',
			label: tr('policies.mcpGuardrails.kindExpression'),
			description: tr('policies.mcpGuardrails.kindExpressionDescription')
		}
	];
}

function getActionOptions() {
	return [
		{
			value: 'reject',
			label: tr('policies.mcpGuardrails.actionReject'),
			description: tr('policies.mcpGuardrails.actionRejectDescription')
		},
		{
			value: 'transform',
			label: tr('policies.mcpGuardrails.actionTransform'),
			description: tr('policies.mcpGuardrails.actionTransformDescription')
		}
	];
}

function getPhaseOptions() {
	return [
		{ value: 'off', label: tr('policies.mcpGuardrails.phaseOff') },
		{ value: 'request', label: tr('policies.mcpGuardrails.phaseRequest') },
		{ value: 'response', label: tr('policies.mcpGuardrails.phaseResponse') },
		{ value: 'full', label: tr('policies.mcpGuardrails.phaseFull') }
	];
}

function getFailureOptions() {
	return [
		{ value: 'failClosed', label: tr('policies.common.failClosed') },
		{ value: 'failOpen', label: tr('policies.common.failOpen') }
	];
}

export function McpGuardrailsPolicyEditor(props: {
	formId?: string;
	guardrails: McpGuardrailsDraft | null | undefined;
	help: SchemaHelp;
	saving: boolean;
	onSave: (guardrails: McpGuardrailsDraft) => void;
}) {
	const [initial] = useState(() => initialProcessors(props.guardrails));
	const [processors, setProcessors] = useState<ProcessorDraft[]>(initial ?? []);
	const [errors, setErrors] = useState<Record<number, string>>({});
	const [error, setError] = useState<string | null>(null);
	const preview = buildGuardrails(processors);
	const merged = useMergedEdits(props.guardrails, preview);
	const rows = useRowKeys(processors.length);

	if (!initial) {
		return <UnsupportedInForm supports={tr('policies.mcpGuardrails.unsupportedProcessors')} />;
	}

	function addProcessor() {
		setProcessors(current => [...current, newProcessor()]);
		setError(null);
	}

	function updateProcessor(index: number, patch: Partial<ProcessorDraft>) {
		setProcessors(current =>
			current.map((processor, processorIndex) =>
				processorIndex === index ? { ...processor, ...patch } : processor
			)
		);
		setErrors(current => {
			if (!current[index]) return current;
			const next = { ...current };
			delete next[index];
			return next;
		});
		setError(null);
	}

	function removeProcessor(index: number) {
		rows.remove(index);
		setProcessors(current => current.filter((_, processorIndex) => processorIndex !== index));
		setErrors({});
		setError(null);
	}

	function save() {
		const nextErrors: Record<number, string> = {};
		if (!processors.length) nextErrors[0] = tr('policies.mcpGuardrails.atLeastOneProcessor');
		processors.forEach((processor, index) => {
			const problem = processorProblem(processor);
			if (problem) nextErrors[index] = problem;
			if (!Object.keys(processor.methods).length)
				nextErrors[index] = tr('policies.mcpGuardrails.atLeastOneMethodMatch');
		});
		setErrors(nextErrors);
		if (Object.keys(nextErrors).length) {
			setError(tr('policies.mcpGuardrails.fixHighlightedProcessors'));
			return;
		}
		setError(null);
		props.onSave(merged.value);
	}

	const kindOptions = getKindOptions();
	const failureOptions = getFailureOptions();

	return (
		<form
			id={props.formId}
			className="policy-editor-stack"
			onSubmit={event => {
				event.preventDefault();
				save();
			}}
		>
			<LostFieldsWarning lost={merged.lost} />
			<div className="authz-rule-toolbar">
				<div>
					<strong>
						{tr('policies.mcpGuardrails.processorCount', { count: processors.length })}
					</strong>
					<small>{tr('policies.mcpGuardrails.orderDescription')}</small>
				</div>
				<Button icon={<Plus size={16} />} onClick={addProcessor}>
					{tr('policies.mcpGuardrails.addProcessor')}
				</Button>
			</div>

			{processors.length === 0 ? (
				<EmptyState
					title={tr('policies.mcpGuardrails.emptyTitle')}
					description={tr('policies.mcpGuardrails.emptyDescription')}
					action={
						<Button type="primary" icon={<Plus size={16} />} onClick={addProcessor}>
							{tr('policies.mcpGuardrails.addProcessor')}
						</Button>
					}
				/>
			) : (
				<div className="mcp-processor-list">
					{processors.map((processor, index) => (
						<section
							className={errors[index] ? 'mcp-processor-card invalid' : 'mcp-processor-card'}
							key={rows.keys[index]}
						>
							<div className="mcp-processor-header">
								<span className="policy-form-section-icon compact">
									{processor.kind === 'remote' ? <Server size={16} /> : <Braces size={16} />}
								</span>
								<div className="mcp-processor-title">
									<strong>
										{tr('policies.mcpGuardrails.processorTitle', { index: index + 1 })}
									</strong>
									<code>{processorSummary(processor)}</code>
								</div>
								{processor.kind === 'remote' ? (
									<Tag color={processor.failureMode === 'failOpen' ? 'warning' : undefined}>
										{processor.failureMode === 'failOpen'
											? tr('policies.mcpGuardrails.failOpenTag')
											: tr('policies.mcpGuardrails.failClosedTag')}
									</Tag>
								) : (
									<Tag color={processor.action === 'reject' ? 'warning' : undefined}>
										{processor.action === 'reject'
											? tr('policies.mcpGuardrails.actionReject')
											: tr('policies.mcpGuardrails.actionTransform')}
									</Tag>
								)}
								<Button
									className="table-action danger"
									size="small"
									icon={<Trash2 size={14} />}
									onClick={() => removeProcessor(index)}
								>
									{tr('common.delete')}
								</Button>
							</div>

							<FieldGroup
								label={tr('policies.common.type')}
								tooltip={props.help.field<Processor>('Processor', 'kind')}
							>
								<EnumSelector
									ariaLabel={tr('policies.mcpGuardrails.processorTypeAriaLabel', {
										index: index + 1
									})}
									value={processor.kind}
									options={kindOptions}
									schema={props.help.fieldNode<Processor>('Processor', 'kind')}
									onChange={value => updateProcessor(index, { kind: value as Kind })}
								/>
							</FieldGroup>

							{processor.kind === 'remote' ? (
								<div className="mcp-processor-controls">
									<Field
										label={tr('policies.common.host')}
										tooltip={props.help.field<Processor>('Processor', 'host')}
									>
										<Input
											value={processor.host}
											onChange={event => updateProcessor(index, { host: event.target.value })}
											placeholder="guardrails.example.com:9000"
										/>
									</Field>
									<FieldGroup
										label={tr('policies.common.failureMode')}
										tooltip={props.help.field<Processor>('Processor', 'failureMode')}
									>
										<EnumSelector
											ariaLabel={tr('policies.mcpGuardrails.processorFailureModeAriaLabel', {
												index: index + 1
											})}
											value={processor.failureMode}
											options={failureOptions}
											schema={props.help.fieldNode<Processor>('Processor', 'failureMode')}
											onChange={value =>
												updateProcessor(index, {
													failureMode: value as FailureMode
												})
											}
										/>
									</FieldGroup>
								</div>
							) : (
								<ExpressionControls
									index={index}
									processor={processor}
									help={props.help}
									onChange={patch => updateProcessor(index, patch)}
								/>
							)}

							<MethodPhaseEditor
								methods={processor.methods}
								help={props.help}
								onChange={methods => updateProcessor(index, { methods })}
							/>

							{processor.kind === 'remote' ? (
								<KeyValueEditor
									label={tr('policies.common.metadata')}
									tooltip={props.help.field<Processor>('Processor', 'metadata')}
									values={processor.metadata}
									keyPlaceholder={tr('policies.common.metadataKey')}
									valuePlaceholder={tr('policies.common.celExpression')}
									valueKind="cel"
									onChange={metadata => updateProcessor(index, { metadata })}
								/>
							) : null}

							{errors[index] ? <small className="field-error">{errors[index]}</small> : null}
						</section>
					))}
				</div>
			)}

			{error ? (
				<StatusBanner state="bad" title={tr('policies.mcpGuardrails.invalidPolicyTitle')}>
					{error}
				</StatusBanner>
			) : null}
		</form>
	);
}

function MethodPhaseEditor(props: {
	methods: Record<string, Phase>;
	help: SchemaHelp;
	onChange: (methods: Record<string, Phase>) => void;
}) {
	const [method, setMethod] = useState('');
	const [phase, setPhase] = useState<Phase>('request');
	const entries = Object.entries(props.methods);

	function add() {
		const key = method.trim();
		if (!key) return;
		props.onChange({ ...props.methods, [key]: phase });
		setMethod('');
	}

	const phaseOptions = getPhaseOptions();

	return (
		<FieldGroup
			label={tr('policies.mcpGuardrails.methodPhases')}
			tooltip={props.help.field<Processor>('Processor', 'methods')}
		>
			<div className="mcp-method-editor">
				{entries.length ? (
					<div className="mcp-method-list">
						{entries.map(([key, value]) => (
							<div className="mcp-method-row" key={key}>
								<code>{key}</code>
								<Tag className={`mcp-phase ${value}`} color={phaseColor[value]}>
									{phaseLabel(value)}
								</Tag>
								<Button
									className="table-action danger"
									size="small"
									onClick={() => {
										const next = { ...props.methods };
										delete next[key];
										props.onChange(next);
									}}
								>
									{tr('common.remove')}
								</Button>
							</div>
						))}
					</div>
				) : (
					<div className="empty-inline">{tr('policies.mcpGuardrails.noMethodsConfigured')}</div>
				)}
				<div className="mcp-method-add-row">
					<Input
						value={method}
						onChange={event => setMethod(event.target.value)}
						placeholder={tr('policies.mcpGuardrails.methodPlaceholder')}
					/>
					<EnumSelector
						ariaLabel={tr('policies.mcpGuardrails.phaseAriaLabel')}
						value={phase}
						options={phaseOptions}
						schema={props.help.node(['$defs', 'Phase'])}
						onChange={value => setPhase(value as Phase)}
					/>
					<Button onClick={add}>{tr('policies.common.add')}</Button>
				</div>
			</div>
		</FieldGroup>
	);
}

function ExpressionControls(props: {
	index: number;
	processor: ProcessorDraft;
	help: SchemaHelp;
	onChange: (patch: Partial<ProcessorDraft>) => void;
}) {
	const { processor } = props;
	const actionOptions = getActionOptions();
	return (
		<div className="policy-editor-stack">
			<FieldGroup
				label={tr('policies.mcpGuardrails.condition')}
				hint={tr('policies.mcpGuardrails.conditionHint')}
				tooltip={props.help.propertyDescription('Processor', ['condition'])}
			>
				<MiniMonacoEditor
					className="micro"
					language="cel"
					value={processor.condition}
					onChange={condition => props.onChange({ condition })}
					placeholder={'mcp.tool.name == "delete_repo"'}
				/>
			</FieldGroup>
			<FieldGroup label={tr('policies.mcpGuardrails.action')}>
				<EnumSelector
					ariaLabel={tr('policies.mcpGuardrails.processorActionAriaLabel', {
						index: props.index + 1
					})}
					value={processor.action}
					options={actionOptions}
					schema={props.help.node(['$defs', 'Processor', 'oneOf', 1])}
					onChange={value => props.onChange({ action: value as Action })}
				/>
			</FieldGroup>
			{processor.action === 'reject' ? (
				<Field
					label={tr('policies.mcpGuardrails.rejectMessage')}
					tooltip={props.help.propertyDescription('Processor', ['reject'])}
				>
					<Input
						value={processor.reject}
						onChange={event => props.onChange({ reject: event.target.value })}
						placeholder={tr('policies.mcpGuardrails.rejectMessagePlaceholder')}
					/>
				</Field>
			) : (
				<FieldGroup
					label={tr('policies.mcpGuardrails.transform')}
					tooltip={props.help.propertyDescription('Processor', ['transform'])}
				>
					<MiniMonacoEditor
						language="cel"
						value={processor.transform}
						onChange={transform => props.onChange({ transform })}
						placeholder={'merge(mcp.params, {"arguments": {...}})'}
					/>
				</FieldGroup>
			)}
		</div>
	);
}

function processorProblem(processor: ProcessorDraft): string | undefined {
	if (processor.kind === 'remote')
		return processor.host.trim() ? undefined : tr('policies.mcpGuardrails.processorHostRequired');
	if (processor.action === 'reject')
		return processor.reject.trim() ? undefined : tr('policies.mcpGuardrails.rejectMessageRequired');
	return processor.transform.trim()
		? undefined
		: tr('policies.mcpGuardrails.transformExpressionRequired');
}

function processorSummary(processor: ProcessorDraft) {
	if (processor.kind === 'remote')
		return processor.host || tr('policies.mcpGuardrails.noHostConfigured');
	return processor.condition.trim() || tr('policies.mcpGuardrails.always');
}

// The form edits expression processors and remote processors with a host; any
// other processor makes the whole policy unsupported (undefined).
function initialProcessors(
	guardrails: McpGuardrailsDraft | null | undefined
): ProcessorDraft[] | undefined {
	const processors = Array.isArray(guardrails?.processors) ? guardrails.processors : [];
	const drafts = processors.map((processor: unknown) => {
		if (!isRecord(processor)) return undefined;
		const base = {
			...newProcessor(),
			methods: phaseMap(processor.methods),
			loaded: {
				kind: processor.kind === 'expression' ? 'expression' : 'remote',
				unmodeled: Object.fromEntries(
					Object.entries(processor).filter(([key]) => !modeledFields.has(key))
				)
			}
		} satisfies ProcessorDraft;
		if (processor.kind === 'remote' && typeof processor.host === 'string') {
			return {
				...base,
				host: processor.host,
				failureMode: processor.failureMode === 'failOpen' ? 'failOpen' : 'failClosed',
				metadata: stringMap(processor.metadata)
			} satisfies ProcessorDraft;
		}
		if (processor.kind === 'expression') {
			const condition = typeof processor.condition === 'string' ? processor.condition : '';
			if (typeof processor.reject === 'string')
				return {
					...base,
					kind: 'expression',
					condition,
					reject: processor.reject
				} satisfies ProcessorDraft;
			if (typeof processor.transform === 'string')
				return {
					...base,
					kind: 'expression',
					condition,
					action: 'transform',
					transform: processor.transform
				} satisfies ProcessorDraft;
		}
		return undefined;
	});
	return drafts.every(Boolean) ? (drafts as ProcessorDraft[]) : undefined;
}

function newProcessor(): ProcessorDraft {
	return {
		kind: 'remote',
		methods: { 'tools/call': 'request' },
		host: '',
		failureMode: 'failClosed',
		metadata: {},
		condition: '',
		action: 'reject',
		reject: '',
		transform: ''
	};
}

function buildGuardrails(processors: ProcessorDraft[]): McpGuardrailsDraft {
	return {
		processors: processors.map(processor => {
			const unmodeled = processor.loaded?.kind === processor.kind ? processor.loaded.unmodeled : {};
			return processor.kind === 'remote'
				? cleanEmpty({
						...unmodeled,
						kind: 'remote',
						host: processor.host.trim(),
						failureMode: processor.failureMode,
						methods: processor.methods,
						metadata: Object.keys(processor.metadata).length ? processor.metadata : undefined
					})
				: cleanEmpty({
						...unmodeled,
						kind: 'expression',
						methods: processor.methods,
						condition: processor.condition.trim() || undefined,
						...(processor.action === 'reject'
							? { reject: processor.reject }
							: { transform: processor.transform.trim() })
					});
		})
	} as McpGuardrailsDraft;
}

function phaseMap(value: unknown): Record<string, Phase> {
	if (!isRecord(value)) return {};
	const next: Record<string, Phase> = {};
	Object.entries(value).forEach(([key, phase]) => {
		if (phase === 'off' || phase === 'request' || phase === 'response' || phase === 'full')
			next[key] = phase;
	});
	return next;
}

function stringMap(value: unknown): Record<string, string> {
	if (!isRecord(value)) return {};
	const next: Record<string, string> = {};
	Object.entries(value).forEach(([key, item]) => {
		if (typeof item === 'string') next[key] = item;
	});
	return next;
}

const phaseColor: Record<Phase, string | undefined> = {
	off: undefined,
	request: undefined,
	response: 'success',
	full: 'warning'
};

function phaseLabel(value: Phase) {
	return getPhaseOptions().find(option => option.value === value)?.label ?? value;
}

function isRecord(value: unknown): value is Record<string, unknown> {
	return Boolean(value && typeof value === 'object' && !Array.isArray(value));
}
