import { Input, InputNumber } from 'antd';
import { useState } from 'react';

import { LostFieldsWarning, UnsupportedInForm, useMergedEdits } from '@/components/EditorContracts';
import { EnumSelector } from '@/components/EnumSelector';
import { MiniMonacoEditor } from '@/components/MiniMonacoEditor';
import { Field, FieldGroup } from '@/components/Primitives';
import type { DirectResponse } from '@/gateway-config';
import { KeyValueEditor } from '@/policies/PolicyFormControls';
import { cleanEmpty } from '@/policies/policyUtils';
import type { SchemaHelp } from '@/schemaHelp';

type BodyMode = 'text' | 'expression';

export function DirectResponsePolicyEditor(props: {
	formId?: string;
	directResponse: DirectResponse | null | undefined;
	help: SchemaHelp;
	saving: boolean;
	onSave: (directResponse: DirectResponse) => void;
}) {
	const initial = props.directResponse;
	const [status, setStatus] = useState<number | null>(initial?.status ?? 200);
	const [bodyMode, setBodyMode] = useState<BodyMode>(
		initial?.bodyExpression ? 'expression' : 'text'
	);
	const [body, setBody] = useState(typeof initial?.body === 'string' ? initial.body : '');
	const [bodyExpression, setBodyExpression] = useState(initial?.bodyExpression ?? '');
	const [headers, setHeaders] = useState<Record<string, string>>(initial?.headers ?? {});
	const merged = useMergedEdits(
		initial,
		cleanEmpty({
			status: status ?? undefined,
			body: bodyMode === 'text' ? body : undefined,
			bodyExpression: bodyMode === 'expression' ? bodyExpression.trim() : undefined,
			headers: Object.keys(headers).length ? headers : undefined
		}) as DirectResponse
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
			{initial?.body != null && typeof initial.body !== 'string' ? (
				<UnsupportedInForm supports="text bodies" />
			) : null}
			<LostFieldsWarning lost={merged.lost} />
			<Field
				label="Status"
				path="status"
				tooltip={props.help.field<DirectResponse>('DirectResponse', 'status')}
			>
				<InputNumber min={100} max={599} precision={0} value={status} onChange={setStatus} />
			</Field>
			<FieldGroup label="Body">
				<EnumSelector<BodyMode>
					ariaLabel="Body"
					value={bodyMode}
					options={[
						{ value: 'text', label: 'Text', description: 'A fixed response body' },
						{
							value: 'expression',
							label: 'CEL expression',
							description: 'Computed from the request'
						}
					]}
					onChange={setBodyMode}
				/>
			</FieldGroup>
			{bodyMode === 'text' ? (
				<Field
					label="Body text"
					path="body"
					tooltip={props.help.field<DirectResponse>('DirectResponse', 'body')}
				>
					<Input.TextArea
						autoSize={{ minRows: 3, maxRows: 12 }}
						value={body}
						onChange={event => setBody(event.target.value)}
						placeholder="ok"
					/>
				</Field>
			) : (
				<FieldGroup
					label="Body expression"
					path="bodyExpression"
					tooltip={props.help.field<DirectResponse>('DirectResponse', 'bodyExpression')}
				>
					<MiniMonacoEditor
						language="cel"
						value={bodyExpression}
						onChange={setBodyExpression}
						placeholder={'"no route for " + request.path'}
					/>
				</FieldGroup>
			)}
			<KeyValueEditor
				label="Headers"
				tooltip={props.help.field<DirectResponse>('DirectResponse', 'headers')}
				values={headers}
				keyPlaceholder="content-type"
				valuePlaceholder={'"application/json"'}
				valueKind="cel"
				quickKeys={['content-type', 'cache-control']}
				onChange={setHeaders}
			/>
		</form>
	);
}
