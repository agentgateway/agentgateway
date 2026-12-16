import { useState } from 'react';

import { LostFieldsWarning, useMergedEdits } from '@/components/EditorContracts';
import { FreeformCombobox } from '@/components/FreeformCombobox';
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
			className="policy-editor-stack timeout-policy"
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
				hint="Total time to receive response headers, including retries."
			>
				<FreeformCombobox
					ariaLabel="Request timeout"
					options={['1s', '5s', '10s', '30s', '60s', '2m', '5m']}
					value={requestTimeout}
					onChange={setRequestTimeout}
					placeholder="30s"
				/>
			</Field>
			<Field
				label="Backend request timeout"
				path="backendRequestTimeout"
				tooltip={props.help.field<TimeoutPolicy>('TimeoutPolicy', 'backendRequestTimeout')}
				hint="Time allowed for each upstream attempt."
			>
				<FreeformCombobox
					ariaLabel="Backend request timeout"
					options={['1s', '5s', '10s', '30s', '60s', '2m', '5m']}
					value={backendRequestTimeout}
					onChange={setBackendRequestTimeout}
					placeholder="10s"
				/>
			</Field>
			<Field
				label="Response idle timeout"
				path="responseIdleTimeout"
				tooltip={props.help.field<TimeoutPolicy>('TimeoutPolicy', 'responseIdleTimeout')}
				hint="Longest wait for more response data. Leave blank or set to 0 to disable."
			>
				<FreeformCombobox
					ariaLabel="Response idle timeout"
					options={['1s', '5s', '10s', '30s', '60s', '2m', '5m']}
					value={responseIdleTimeout}
					onChange={setResponseIdleTimeout}
					placeholder="60s"
				/>
			</Field>
		</form>
	);
}
