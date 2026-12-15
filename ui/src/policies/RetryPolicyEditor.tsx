import { Button, Input, InputNumber, Select } from 'antd';
import { ChevronDown, ChevronRight } from 'lucide-react';
import { useState } from 'react';

import { LostFieldsWarning, useMergedEdits } from '@/components/EditorContracts';
import { FreeformCombobox } from '@/components/FreeformCombobox';
import { Field, FieldGroup } from '@/components/Primitives';
import type { RetryPolicy } from '@/gateway-config';
import { cleanEmpty } from '@/policies/policyUtils';
import { celInput } from '@/policies/TransformationFields';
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
	const [showConditions, setShowConditions] = useState(Boolean(condition || precondition));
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
			<div className="form-grid retry-settings">
				<Field
					label="Max retries"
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
					<FreeformCombobox
						ariaLabel="Backoff"
						options={['50ms', '100ms', '250ms', '500ms', '1s', '2s']}
						value={backoff}
						onChange={setBackoff}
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
			<div className="retry-conditions">
				<Button
					type="text"
					size="small"
					aria-expanded={showConditions}
					icon={showConditions ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
					onClick={() => setShowConditions(!showConditions)}
				>
					Retry conditions
				</Button>
				{showConditions && (
					<>
						<Field
							label="Request precondition"
							path="precondition"
							tooltip={props.help.field<RetryPolicy>('RetryPolicy', 'precondition')}
							hint="Only requests that match can be retried."
						>
							<Input.TextArea
								{...celInput}
								aria-label="Request precondition"
								value={precondition}
								onChange={event => setPrecondition(event.target.value)}
								placeholder='request.method == "GET"'
							/>
						</Field>
						<Field
							label="Response condition"
							path="condition"
							tooltip={props.help.field<RetryPolicy>('RetryPolicy', 'condition')}
							hint="Retry matching responses even if their status code isn’t selected."
						>
							<Input.TextArea
								{...celInput}
								aria-label="Response condition"
								value={condition}
								onChange={event => setCondition(event.target.value)}
								placeholder="response.code >= 500"
							/>
						</Field>
					</>
				)}
			</div>
		</form>
	);
}
