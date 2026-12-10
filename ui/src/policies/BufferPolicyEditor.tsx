import { InputNumber } from 'antd';
import { useState } from 'react';

import { LostFieldsWarning, useMergedEdits } from '@/components/EditorContracts';
import { EnumSelector } from '@/components/EnumSelector';
import { Field, FieldGroup } from '@/components/Primitives';
import type { Buffer, BufferBody } from '@/gateway-config';
import { OptionCheckbox } from '@/policies/PolicyFormControls';
import { cleanEmpty } from '@/policies/policyUtils';
import type { SchemaHelp } from '@/schemaHelp';

type BodyDraft = {
	enabled: boolean;
	maxBytes: number | null;
	failureMode: NonNullable<BufferBody['failureMode']>;
};

export function BufferPolicyEditor(props: {
	formId?: string;
	buffer: Buffer | null | undefined;
	help: SchemaHelp;
	saving: boolean;
	onSave: (buffer: Buffer) => void;
}) {
	// A new policy buffers requests, the common case.
	const [request, setRequest] = useState(() => bodyDraft(props.buffer ? props.buffer.request : {}));
	const [response, setResponse] = useState(() => bodyDraft(props.buffer?.response));
	const merged = useMergedEdits(
		props.buffer,
		cleanEmpty({ request: bodyValue(request), response: bodyValue(response) }) as Buffer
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
			<BodyFields
				label="Request"
				title="Buffer request bodies"
				description="Read the whole request body before forwarding it upstream."
				tooltip={props.help.field<Buffer>('Buffer', 'request')}
				help={props.help}
				value={request}
				onChange={setRequest}
			/>
			<BodyFields
				label="Response"
				title="Buffer response bodies"
				description="Read the whole upstream response before sending it to the client."
				tooltip={props.help.field<Buffer>('Buffer', 'response')}
				help={props.help}
				value={response}
				onChange={setResponse}
			/>
		</form>
	);
}

function BodyFields(props: {
	label: string;
	title: string;
	description: string;
	tooltip?: string;
	help: SchemaHelp;
	value: BodyDraft;
	onChange: (value: BodyDraft) => void;
}) {
	const patch = (next: Partial<BodyDraft>) => props.onChange({ ...props.value, ...next });
	return (
		<FieldGroup label={props.label} tooltip={props.tooltip}>
			<OptionCheckbox
				checked={props.value.enabled}
				onChange={enabled => patch({ enabled })}
				title={props.title}
				description={props.description}
			/>
			{props.value.enabled ? (
				<div className="form-grid">
					<Field
						label="Max bytes"
						tooltip={props.help.field<BufferBody>('BufferBody', 'maxBytes')}
						hint="Unset uses the gateway's default limit."
					>
						<InputNumber
							min={0}
							precision={0}
							value={props.value.maxBytes}
							onChange={maxBytes => patch({ maxBytes })}
							placeholder="1048576"
						/>
					</Field>
					<FieldGroup
						label="When too large"
						tooltip={props.help.field<BufferBody>('BufferBody', 'failureMode')}
					>
						<EnumSelector
							ariaLabel="When too large"
							value={props.value.failureMode}
							options={[
								{ value: 'failClosed', label: 'Reject', description: 'Fail the request' },
								{
									value: 'failOpen',
									label: 'Continue',
									description: 'Buffer up to the limit, stream the rest'
								}
							]}
							onChange={failureMode => patch({ failureMode })}
						/>
					</FieldGroup>
				</div>
			) : null}
		</FieldGroup>
	);
}

function bodyDraft(value: BufferBody | null | undefined): BodyDraft {
	return {
		enabled: Boolean(value),
		maxBytes: value?.maxBytes ?? null,
		failureMode: value?.failureMode ?? 'failClosed'
	};
}

function bodyValue(draft: BodyDraft): BufferBody | undefined {
	if (!draft.enabled) return undefined;
	return { maxBytes: draft.maxBytes ?? undefined, failureMode: draft.failureMode };
}
