import { Input } from 'antd';
import { useState } from 'react';

import { LostFieldsWarning, UnsupportedInForm, useMergedEdits } from '@/components/EditorContracts';
import { Field, FieldGroup, SegmentedControl } from '@/components/Primitives';
import type { HTTP } from '@/gateway-config';
import { cleanEmpty } from '@/policies/policyUtils';
import type { SchemaHelp } from '@/schemaHelp';

type Version = 'auto' | 'HTTP/1.1' | 'HTTP/2.0';

export function BackendHttpPolicyEditor(props: {
	formId?: string;
	http: HTTP | null | undefined;
	help: SchemaHelp;
	saving: boolean;
	onSave: (http: HTTP) => void;
}) {
	const initialVersion = props.http?.version;
	const [version, setVersion] = useState<Version>(
		initialVersion === 'HTTP/1.1' || initialVersion === 'HTTP/2.0' ? initialVersion : 'auto'
	);
	const [requestTimeout, setRequestTimeout] = useState(props.http?.requestTimeout ?? '');
	const [maxConnectionDuration, setMaxConnectionDuration] = useState(
		props.http?.maxConnectionDuration ?? ''
	);
	const merged = useMergedEdits(
		props.http,
		cleanEmpty({
			version: version === 'auto' ? undefined : version,
			requestTimeout: requestTimeout.trim(),
			maxConnectionDuration: maxConnectionDuration.trim()
		}) as HTTP
	);
	const tip = (path: keyof HTTP) => props.help.field<HTTP>('HTTP', path);

	if (initialVersion && initialVersion !== 'HTTP/1.1' && initialVersion !== 'HTTP/2.0') {
		return <UnsupportedInForm supports="HTTP/1.1 and HTTP/2" />;
	}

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
			<FieldGroup label="Version" tooltip={tip('version')}>
				<SegmentedControl<Version>
					ariaLabel="Version"
					value={version}
					options={[
						{ value: 'auto', label: 'Automatic', description: 'Negotiated with the backend' },
						{ value: 'HTTP/1.1', label: 'HTTP/1.1' },
						{ value: 'HTTP/2.0', label: 'HTTP/2' }
					]}
					onChange={setVersion}
				/>
			</FieldGroup>
			<div className="form-grid">
				<Field label="Request timeout" path="requestTimeout" tooltip={tip('requestTimeout')}>
					<Input
						value={requestTimeout}
						onChange={event => setRequestTimeout(event.target.value)}
						placeholder="30s"
					/>
				</Field>
				<Field
					label="Max connection duration"
					path="maxConnectionDuration"
					tooltip={tip('maxConnectionDuration')}
				>
					<Input
						value={maxConnectionDuration}
						onChange={event => setMaxConnectionDuration(event.target.value)}
						placeholder="1h"
					/>
				</Field>
			</div>
		</form>
	);
}
