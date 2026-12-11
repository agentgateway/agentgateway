import { Input } from 'antd';

import { MiniMonacoEditor } from '@/components/MiniMonacoEditor';
import { FieldGroup, SegmentedControl } from '@/components/Primitives';
import {
	type AuthorizationLocationDraft,
	authorizationLocationFrom,
	authorizationLocationToValue,
	CredentialLocationSetting
} from '@/policies/AuthorizationLocation';
import { secretFrom, secretToValue } from '@/policies/backendAuth/common';
import { cleanEmpty, isRecord } from '@/policies/policyUtils';
import type { SchemaHelp } from '@/schemaHelp';

export type KeyDraft = {
	source: 'inline' | 'file' | 'expression';
	inline: string;
	file: string;
	expression: string;
	location: AuthorizationLocationDraft;
};

// Also reads the legacy shorthand, where `key` is the secret itself.
export function keyDraftFrom(value: unknown): KeyDraft {
	const key = isRecord(value) && !('file' in value) ? value : { value };
	const secret = secretFrom(key.value);
	return {
		source:
			typeof key.expression === 'string'
				? 'expression'
				: secret.mode === 'file'
					? 'file'
					: 'inline',
		inline: secret.mode === 'inline' ? secret.value : '',
		file: secret.mode === 'file' ? secret.value : '',
		expression: typeof key.expression === 'string' ? key.expression : '',
		location: authorizationLocationFrom(key.location)
	};
}

export function keyDraftToValue(draft: KeyDraft): unknown {
	return (
		cleanEmpty({
			value:
				draft.source === 'expression'
					? undefined
					: secretToValue({ mode: draft.source, value: draft[draft.source] }),
			expression: draft.source === 'expression' ? draft.expression.trim() : undefined,
			location: authorizationLocationToValue(draft.location)
		}) ?? {}
	);
}

export function KeyFields(props: {
	value: KeyDraft;
	help: SchemaHelp;
	onChange: (next: KeyDraft) => void;
}) {
	const patch = (next: Partial<KeyDraft>) => props.onChange({ ...props.value, ...next });
	const source = props.value.source;
	return (
		<>
			<FieldGroup
				label="Key"
				path={source === 'expression' ? 'key.expression' : 'key.value'}
				tooltip={props.help.field(
					'BackendAuth',
					source === 'expression' ? 'key.expression' : 'key.value'
				)}
				hint={
					source === 'file'
						? 'The file is watched, so rotating it takes effect without a restart.'
						: source === 'expression'
							? 'If it fails or does not return a string, the location is cleared instead.'
							: undefined
				}
				missing={!props.value[source].trim()}
			>
				<div className="policy-editor-stack compact">
					<SegmentedControl<KeyDraft['source']>
						ariaLabel="Key source"
						value={source}
						options={[
							{ value: 'inline', label: 'Inline' },
							{ value: 'file', label: 'File' },
							{ value: 'expression', label: 'CEL expression' }
						]}
						onChange={next => patch({ source: next })}
					/>
					{source === 'inline' ? (
						<Input.Password
							aria-label="Key value"
							value={props.value.inline}
							onChange={event => patch({ inline: event.target.value })}
							placeholder="sk-..."
						/>
					) : source === 'file' ? (
						<Input
							aria-label="Key file"
							value={props.value.file}
							onChange={event => patch({ file: event.target.value })}
							placeholder="/etc/agentgateway/api-key"
						/>
					) : (
						<MiniMonacoEditor
							className="micro"
							language="cel"
							value={props.value.expression}
							onChange={expression => patch({ expression })}
							placeholder={'request.headers["x-upstream-key"]'}
						/>
					)}
				</div>
			</FieldGroup>
			<CredentialLocationSetting
				value={props.value.location}
				help={props.help}
				defaultDescription="Default: Authorization: Bearer <key>"
				description="Override where the key is sent."
				allowExpression={false}
				onChange={location => patch({ location })}
			/>
		</>
	);
}
