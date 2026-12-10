import { useState } from 'react';

import { LostFieldsWarning, useMergedEdits } from '@/components/EditorContracts';
import { MiniMonacoEditor } from '@/components/MiniMonacoEditor';
import { Field } from '@/components/Primitives';
import type { SessionAffinityPolicy } from '@/gateway-config';
import type { SchemaHelp } from '@/schemaHelp';

export function SessionAffinityPolicyEditor(props: {
	formId?: string;
	sessionAffinity: SessionAffinityPolicy | null | undefined;
	help: SchemaHelp;
	saving: boolean;
	onSave: (sessionAffinity: SessionAffinityPolicy) => void;
}) {
	const [source, setSource] = useState(props.sessionAffinity?.source ?? '');
	const merged = useMergedEdits(props.sessionAffinity, {
		source: source.trim()
	} as SessionAffinityPolicy);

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
				label="Affinity key"
				path="source"
				tooltip={props.help.field<SessionAffinityPolicy>('SessionAffinityPolicy', 'source')}
				hint="Requests with the same value go to the same endpoint while the set of endpoints stays the same."
				missing={!source.trim()}
			>
				<MiniMonacoEditor
					className="micro"
					language="cel"
					value={source}
					onChange={setSource}
					placeholder='request.headers["x-session-id"]'
				/>
			</Field>
		</form>
	);
}
