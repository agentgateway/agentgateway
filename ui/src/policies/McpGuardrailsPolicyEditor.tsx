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
import { useLocale } from '@/i18n';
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

const kindOptions = [
	{ value: 'remote', label: 'Remote', description: 'External MCP policy service' },
	{ value: 'expression', label: 'Expression', description: 'In-process CEL' }
];

const actionOptions = [
	{ value: 'reject', label: 'Reject', description: 'Deny matching requests' },
	{ value: 'transform', label: 'Transform', description: 'Rewrite params or result' }
];

const phaseOptions = [
	{ value: 'off', label: 'Off' },
	{ value: 'request', label: 'Request' },
	{ value: 'response', label: 'Response' },
	{ value: 'full', label: 'Full' }
];

const failureOptions = [
	{ value: 'failClosed', label: 'Fail closed' },
	{ value: 'failOpen', label: 'Fail open' }
];

export function McpGuardrailsPolicyEditor(props: {
	formId?: string;
	guardrails: McpGuardrailsDraft | null | undefined;
	help: SchemaHelp;
	saving: boolean;
	onSave: (guardrails: McpGuardrailsDraft) => void;
}) {
	const { t } = useLocale();
	const [initial] = useState(() => initialProcessors(props.guardrails));
	const [processors, setProcessors] = useState<ProcessorDraft[]>(initial ?? []);
	const [errors, setErrors] = useState<Record<number, string>>({});
	const [error, setError] = useState<string | null>(null);
	const preview = buildGuardrails(processors);
	const merged = useMergedEdits(props.guardrails, preview);
	const rows = useRowKeys(processors.length);

	if (!initial) {
		return (
			<UnsupportedInForm supports="expression processors and remote processors with a host target" />
		);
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
		if (!processors.length) nextErrors[0] = 'At least one processor is required.';
		processors.forEach((processor, index) => {
			const problem = processorProblem(processor);
			if (problem) nextErrors[index] = problem;
			if (!Object.keys(processor.methods).length)
				nextErrors[index] = 'Add at least one MCP method match.';
		});
		setErrors(nextErrors);
		if (Object.keys(nextErrors).length) {
			setError('Fix the highlighted processors before saving.');
			return;
		}
		setError(null);
		props.onSave(merged.value);
	}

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
						{processors.length} {processors.length === 1 ? 'processor' : 'processors'}
					</strong>
					<small>{t('Processors run in order; the first rejection stops the request.')}</small>
				</div>
				<Button icon={<Plus size={16} />} onClick={addProcessor}>
					{t('Add processor')}
				</Button>
			</div>

			{processors.length === 0 ? (
				<EmptyState
					title={t('No MCP guardrail processors')}
					description={t(
						'Add a remote policy service or CEL expression to inspect MCP requests and responses.'
					)}
					action={
						<Button type="primary" icon={<Plus size={16} />} onClick={addProcessor}>
							{t('Add processor')}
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
										{t('Processor ')}
										{index + 1}
									</strong>
									<code>{processorSummary(processor)}</code>
								</div>
								{processor.kind === 'remote' ? (
									<Tag color={processor.failureMode === 'failOpen' ? 'warning' : undefined}>
										{processor.failureMode === 'failOpen' ? t('Fail open') : t('Fail closed')}
									</Tag>
								) : (
									<Tag color={processor.action === 'reject' ? 'warning' : undefined}>
										{processor.action === 'reject' ? t('Reject') : t('Transform')}
									</Tag>
								)}
								<Button
									className="table-action danger"
									size="small"
									icon={<Trash2 size={14} />}
									onClick={() => removeProcessor(index)}
								>
									{t('Delete')}
								</Button>
							</div>

							<FieldGroup
								label={t('Type')}
								tooltip={props.help.field<Processor>('Processor', 'kind')}
							>
								<EnumSelector
									ariaLabel={t('Processor {value1} type', { value1: index + 1 })}
									value={processor.kind}
									options={kindOptions}
									schema={props.help.fieldNode<Processor>('Processor', 'kind')}
									onChange={value => updateProcessor(index, { kind: value as Kind })}
								/>
							</FieldGroup>

							{processor.kind === 'remote' ? (
								<div className="mcp-processor-controls">
									<Field
										label={t('Host')}
										tooltip={props.help.field<Processor>('Processor', 'host')}
									>
										<Input
											value={processor.host}
											onChange={event => updateProcessor(index, { host: event.target.value })}
											placeholder="guardrails.example.com:9000"
										/>
									</Field>
									<FieldGroup
										label={t('Failure mode')}
										tooltip={props.help.field<Processor>('Processor', 'failureMode')}
									>
										<EnumSelector
											ariaLabel={t('Processor {value1} failure mode', { value1: index + 1 })}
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
									label={t('Metadata')}
									tooltip={props.help.field<Processor>('Processor', 'metadata')}
									values={processor.metadata}
									keyPlaceholder="metadata key"
									valuePlaceholder="CEL expression"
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
				<StatusBanner state="bad" title={t('Invalid MCP guardrails policy')}>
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
	const { t } = useLocale();
	const [method, setMethod] = useState('');
	const [phase, setPhase] = useState<Phase>('request');
	const entries = Object.entries(props.methods);

	function add() {
		const key = method.trim();
		if (!key) return;
		props.onChange({ ...props.methods, [key]: phase });
		setMethod('');
	}

	return (
		<FieldGroup
			label={t('Method phases')}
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
									{t('Remove')}
								</Button>
							</div>
						))}
					</div>
				) : (
					<div className="empty-inline">{t('No MCP methods configured.')}</div>
				)}
				<div className="mcp-method-add-row">
					<Input
						value={method}
						onChange={event => setMethod(event.target.value)}
						placeholder={t('tools/call, prompts/*, or *')}
					/>
					<EnumSelector
						ariaLabel={t('Phase')}
						value={phase}
						options={phaseOptions}
						schema={props.help.node(['$defs', 'Phase'])}
						onChange={value => setPhase(value as Phase)}
					/>
					<Button onClick={add}>{t('Add')}</Button>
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
	const { t } = useLocale();
	const { processor } = props;
	return (
		<div className="policy-editor-stack">
			<FieldGroup
				label={t('Condition')}
				hint={t('Optional. When empty, the action applies to every matched method.')}
				tooltip={props.help.propertyDescription('Processor', ['condition'])}
			>
				<MiniMonacoEditor
					className="micro"
					language="cel"
					value={processor.condition}
					onChange={condition => props.onChange({ condition })}
					placeholder={t('mcp.tool.name == "delete_repo"')}
				/>
			</FieldGroup>
			<FieldGroup label={t('Action')}>
				<EnumSelector
					ariaLabel={t('Processor {value1} action', { value1: props.index + 1 })}
					value={processor.action}
					options={actionOptions}
					schema={props.help.node(['$defs', 'Processor', 'oneOf', 1])}
					onChange={value => props.onChange({ action: value as Action })}
				/>
			</FieldGroup>
			{processor.action === 'reject' ? (
				<Field
					label={t('Reject message')}
					tooltip={props.help.propertyDescription('Processor', ['reject'])}
				>
					<Input
						value={processor.reject}
						onChange={event => props.onChange({ reject: event.target.value })}
						placeholder={t('This tool is not allowed')}
					/>
				</Field>
			) : (
				<FieldGroup
					label={t('Transform')}
					tooltip={props.help.propertyDescription('Processor', ['transform'])}
				>
					<MiniMonacoEditor
						language="cel"
						value={processor.transform}
						onChange={transform => props.onChange({ transform })}
						placeholder={t('merge(mcp.params, {"arguments": {...}})')}
					/>
				</FieldGroup>
			)}
		</div>
	);
}

function processorProblem(processor: ProcessorDraft): string | undefined {
	if (processor.kind === 'remote')
		return processor.host.trim() ? undefined : 'Processor host is required.';
	if (processor.action === 'reject')
		return processor.reject.trim() ? undefined : 'Reject message is required.';
	return processor.transform.trim() ? undefined : 'Transform expression is required.';
}

function processorSummary(processor: ProcessorDraft) {
	if (processor.kind === 'remote') return processor.host || 'No host configured';
	return processor.condition.trim() || 'Always';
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
	return phaseOptions.find(option => option.value === value)?.label ?? value;
}

function isRecord(value: unknown): value is Record<string, unknown> {
	return Boolean(value && typeof value === 'object' && !Array.isArray(value));
}
