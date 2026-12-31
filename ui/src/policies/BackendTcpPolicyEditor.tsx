import { Input, InputNumber } from 'antd';
import { HeartPulse } from 'lucide-react';
import { useState } from 'react';

import { LostFieldsWarning, useMergedEdits } from '@/components/EditorContracts';
import { Field } from '@/components/Primitives';
import type { KeepaliveConfig, TCP } from '@/gateway-config';
import { OptionCheckbox } from '@/policies/PolicyFormControls';
import { PolicySection } from '@/policies/PolicyLayout';
import { cleanEmpty } from '@/policies/policyUtils';
import type { SchemaHelp } from '@/schemaHelp';

export function BackendTcpPolicyEditor(props: {
	formId?: string;
	tcp: TCP | null | undefined;
	help: SchemaHelp;
	saving: boolean;
	onSave: (tcp: TCP) => void;
}) {
	const keepalives = props.tcp?.keepalives;
	const [connectTimeout, setConnectTimeout] = useState(props.tcp?.connectTimeout ?? '');
	const [enabled, setEnabled] = useState(keepalives?.enabled ?? true);
	const [time, setTime] = useState(keepalives?.time ?? '');
	const [interval, setInterval] = useState(keepalives?.interval ?? '');
	const [retries, setRetries] = useState<number | null>(keepalives?.retries ?? null);
	// Unset inherits the gateway's backend keepalive setting, so an explicit value stays explicit.
	const keepaliveValue = cleanEmpty({
		enabled: keepalives?.enabled !== undefined || !enabled ? enabled : undefined,
		time: enabled ? time.trim() : undefined,
		interval: enabled ? interval.trim() : undefined,
		retries: enabled ? (retries ?? undefined) : undefined
	}) as KeepaliveConfig;
	const merged = useMergedEdits(
		props.tcp,
		cleanEmpty({
			connectTimeout: connectTimeout.trim(),
			keepalives: Object.keys(keepaliveValue).length ? keepaliveValue : undefined
		}) as TCP
	);
	const tip = (path: keyof KeepaliveConfig) =>
		props.help.field<KeepaliveConfig>('KeepaliveConfig', path);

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
				label="Connect timeout"
				path="connectTimeout"
				tooltip={props.help.field<TCP>('TCP', 'connectTimeout')}
			>
				<Input
					value={connectTimeout}
					onChange={event => setConnectTimeout(event.target.value)}
					placeholder="10s"
				/>
			</Field>
			<PolicySection
				icon={<HeartPulse size={17} />}
				title="Keepalives"
				description={props.help.field<TCP>('TCP', 'keepalives')}
			>
				<OptionCheckbox
					checked={enabled}
					onChange={setEnabled}
					title="Send keepalive probes"
					description="Detects backend connections that died without closing."
				/>
				{enabled ? (
					<div className="form-grid three">
						<Field label="Idle time" path="keepalives.time" tooltip={tip('time')}>
							<Input
								value={time}
								onChange={event => setTime(event.target.value)}
								placeholder="3m0s"
							/>
						</Field>
						<Field label="Probe interval" path="keepalives.interval" tooltip={tip('interval')}>
							<Input
								value={interval}
								onChange={event => setInterval(event.target.value)}
								placeholder="3m0s"
							/>
						</Field>
						<Field label="Probes" path="keepalives.retries" tooltip={tip('retries')}>
							<InputNumber
								min={0}
								precision={0}
								value={retries}
								onChange={setRetries}
								placeholder="9"
							/>
						</Field>
					</div>
				) : null}
			</PolicySection>
		</form>
	);
}
