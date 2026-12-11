import { Input, InputNumber, Select } from 'antd';
import { useState } from 'react';

import { LostFieldsWarning, useMergedEdits } from '@/components/EditorContracts';
import { MiniMonacoEditor } from '@/components/MiniMonacoEditor';
import { Field, FieldGroup } from '@/components/Primitives';
import type { RetryPolicy } from '@/gateway-config';
import { cleanEmpty } from '@/policies/policyUtils';
import type { SchemaHelp } from '@/schemaHelp';

const retryableCodes = [
	['429', 'Too Many Requests'],
	['500', 'Internal Server Error'],
	['502', 'Bad Gateway'],
	['503', 'Service Unavailable'],
	['504', 'Gateway Timeout']
];

export function RetryPolicyEditor(props: {
	formId?: string;
	retry: RetryPolicy | null | undefined;
	help: SchemaHelp;
	saving: boolean;
	onSave: (retry: RetryPolicy) => void;
}) {
	const [attempts, setAttempts] = useState<number | null>(props.retry?.attempts ?? 1);
	const [backoff, setBackoff] = useState(props.retry?.backoff ?? '');
	const [codes, setCodes] = useState((props.retry?.codes ?? []).map(String));
	const [condition, setCondition] = useState(props.retry?.condition ?? '');
	const [precondition, setPrecondition] = useState(props.retry?.precondition ?? '');
	const merged = useMergedEdits(
		props.retry,
		cleanEmpty({
			attempts: attempts ?? undefined,
			backoff: backoff.trim() || undefined,
			codes: codes.map(Number).filter(code => Number.isInteger(code)),
			condition: condition.trim() || undefined,
			precondition: precondition.trim() || undefined
		}) as RetryPolicy
	);

	return (
		<form
			id={props.formId}
			className="policy-editor-stack"
			onSubmit={event => {
				event.preventDefault();
				props.onSave(merged.value);
			}}
		>
			<LostFieldsWarning lost={merged.lost} />
			<div className="form-grid">
				<Field
					label="Attempts"
					path="attempts"
					tooltip={props.help.field<RetryPolicy>('RetryPolicy', 'attempts')}
				>
					<InputNumber min={0} max={255} precision={0} value={attempts} onChange={setAttempts} />
				</Field>
				<Field
					label="Backoff"
					path="backoff"
					tooltip={props.help.field<RetryPolicy>('RetryPolicy', 'backoff')}
				>
					<Input
						value={backoff}
						onChange={event => setBackoff(event.target.value)}
						placeholder="250ms"
					/>
				</Field>
			</div>
			<FieldGroup
				label="Retry on status codes"
				path="codes"
				tooltip={props.help.field<RetryPolicy>('RetryPolicy', 'codes')}
			>
				<Select
					mode="tags"
					aria-label="Retry on status codes"
					value={codes}
					onChange={(values: string[]) => setCodes(values.filter(value => /^\d{3}$/.test(value)))}
					tokenSeparators={[',', ' ']}
					placeholder="Pick or type status codes"
					options={retryableCodes.map(([code, label]) => ({
						value: code,
						label: `${code} ${label}`
					}))}
					labelRender={({ value }) => String(value)}
				/>
			</FieldGroup>
			<FieldGroup
				label="Retry condition"
				path="condition"
				tooltip={props.help.field<RetryPolicy>('RetryPolicy', 'condition')}
				hint="Also retry when this is true for a response."
			>
				<MiniMonacoEditor
					className="micro"
					language="cel"
					value={condition}
					onChange={setCondition}
					placeholder="response.code >= 500"
				/>
			</FieldGroup>
			<FieldGroup
				label="Precondition"
				path="precondition"
				tooltip={props.help.field<RetryPolicy>('RetryPolicy', 'precondition')}
				hint="When false for a request, it is never retried and its body is not buffered."
			>
				<MiniMonacoEditor
					className="micro"
					language="cel"
					value={precondition}
					onChange={setPrecondition}
					placeholder='request.method == "GET"'
				/>
			</FieldGroup>
		</form>
	);
}
