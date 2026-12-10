import { Input } from 'antd';
import { useState } from 'react';

import { LostFieldsWarning, useMergedEdits } from '@/components/EditorContracts';
import { Field } from '@/components/Primitives';
import type { TimeoutPolicy } from '@/gateway-config';
import { cleanEmpty } from '@/policies/policyUtils';
import type { SchemaHelp } from '@/schemaHelp';

export function TimeoutPolicyEditor(props: {
	formId?: string;
	timeout: TimeoutPolicy | null | undefined;
	help: SchemaHelp;
	saving: boolean;
	onSave: (timeout: TimeoutPolicy) => void;
}) {
	const [requestTimeout, setRequestTimeout] = useState(props.timeout?.requestTimeout ?? '');
	const [backendRequestTimeout, setBackendRequestTimeout] = useState(
		props.timeout?.backendRequestTimeout ?? ''
	);
	const [responseIdleTimeout, setResponseIdleTimeout] = useState(
		props.timeout?.responseIdleTimeout ?? ''
	);
	const merged = useMergedEdits(
		props.timeout,
		cleanEmpty({
			requestTimeout: requestTimeout.trim() || undefined,
			backendRequestTimeout: backendRequestTimeout.trim() || undefined,
			responseIdleTimeout: responseIdleTimeout.trim() || undefined
		}) as TimeoutPolicy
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
			<Field
				label="Request timeout"
				path="requestTimeout"
				tooltip={props.help.field<TimeoutPolicy>('TimeoutPolicy', 'requestTimeout')}
				hint="From the start of the request until response headers arrive."
			>
				<Input
					value={requestTimeout}
					onChange={event => setRequestTimeout(event.target.value)}
					placeholder="30s"
				/>
			</Field>
			<Field
				label="Backend request timeout"
				path="backendRequestTimeout"
				tooltip={props.help.field<TimeoutPolicy>('TimeoutPolicy', 'backendRequestTimeout')}
				hint="Per upstream attempt, so each retry gets its own budget."
			>
				<Input
					value={backendRequestTimeout}
					onChange={event => setBackendRequestTimeout(event.target.value)}
					placeholder="10s"
				/>
			</Field>
			<Field
				label="Response idle timeout"
				path="responseIdleTimeout"
				tooltip={props.help.field<TimeoutPolicy>('TimeoutPolicy', 'responseIdleTimeout')}
				hint="Longest gap between response body frames. Unset or 0 disables it."
			>
				<Input
					value={responseIdleTimeout}
					onChange={event => setResponseIdleTimeout(event.target.value)}
					placeholder="60s"
				/>
			</Field>
		</form>
	);
}
