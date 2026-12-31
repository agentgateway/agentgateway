import { Input } from 'antd';
import { useState } from 'react';

import { LostFieldsWarning, UnsupportedInForm, useMergedEdits } from '@/components/EditorContracts';
import { Field, FieldGroup, SegmentedControl } from '@/components/Primitives';
import type { Tunnel } from '@/gateway-config';
import { TrafficPolicySection } from '@/pages/traffic/TrafficPolicySection';
import { isRecord } from '@/policies/policyUtils';
import type { SchemaHelp } from '@/schemaHelp';

type Mode = 'auto' | 'connect';

export function BackendTunnelPolicyEditor(props: {
	formId?: string;
	backendTunnel: Tunnel | null | undefined;
	help: SchemaHelp;
	saving: boolean;
	onSave: (backendTunnel: Tunnel) => void;
}) {
	const initial = props.backendTunnel;
	const proxy: Record<string, unknown> = isRecord(initial?.proxy) ? initial.proxy : {};
	const [host, setHost] = useState(typeof proxy.host === 'string' ? proxy.host : '');
	const [mode, setMode] = useState<Mode>(initial?.mode === 'connect' ? 'connect' : 'auto');
	const [policies, setPolicies] = useState(
		(initial?.policies ?? null) as Record<string, unknown> | null
	);
	const merged = useMergedEdits(initial, {
		proxy: { host: host.trim() },
		...(mode === 'connect' ? { mode } : {}),
		...(policies ? { policies } : {})
	} as Tunnel);
	const tip = (path: keyof Tunnel) => props.help.field<Tunnel>('Tunnel', path);

	if (initial && !('host' in proxy)) {
		return <UnsupportedInForm supports="proxies given as a host" />;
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
			<Field label="Proxy" path="proxy.host" tooltip={tip('proxy')} missing={!host.trim()}>
				<Input
					value={host}
					onChange={event => setHost(event.target.value)}
					placeholder="proxy.internal:3128"
				/>
			</Field>
			<FieldGroup label="Mode" tooltip={tip('mode')} hint={props.help.variant('TunnelMode', mode)}>
				<SegmentedControl<Mode>
					ariaLabel="Mode"
					value={mode}
					options={[
						{ value: 'auto', label: 'Automatic' },
						{ value: 'connect', label: 'Always CONNECT' }
					]}
					onChange={setMode}
				/>
			</FieldGroup>
			<TrafficPolicySection
				title="Proxy policies"
				schemaRoot="SimpleLocalBackendPolicies"
				policies={policies}
				onChange={setPolicies}
			/>
		</form>
	);
}
