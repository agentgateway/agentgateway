import { Checkbox, Input, Select } from 'antd';
import { useState } from 'react';

import { LostFieldsWarning, UnsupportedInForm, useMergedEdits } from '@/components/EditorContracts';
import { Field, FieldGroup } from '@/components/Primitives';
import type { KeyExchangeGroup, LocalBackendTLS } from '@/gateway-config';
import { AuthList, authListValues } from '@/policies/AuthenticationFields';
import { AuthSteps } from '@/policies/backendAuth/AuthFields';
import { cleanEmpty } from '@/policies/policyUtils';
import type { SchemaHelp } from '@/schemaHelp';

const keyExchangeGroups: KeyExchangeGroup[] = [
	'X25519',
	'P-256',
	'P-384',
	'X25519_MLKEM768',
	'MLKEM1024'
];

export function BackendTlsPolicyEditor(props: {
	formId?: string;
	backendTLS: LocalBackendTLS | null | undefined;
	help: SchemaHelp;
	saving: boolean;
	onSave: (backendTLS: LocalBackendTLS) => void;
}) {
	const initial = props.backendTLS;
	const [root, setRoot] = useState(initial?.root ?? '');
	const [cert, setCert] = useState(initial?.cert ?? '');
	const [key, setKey] = useState(initial?.key ?? '');
	const [hostname, setHostname] = useState(initial?.hostname ?? '');
	const [subjectAltNames, setSubjectAltNames] = useState(initial?.subjectAltNames ?? []);
	const [alpn, setAlpn] = useState(initial?.alpn ?? []);
	const [groups, setGroups] = useState(initial?.keyExchangeGroups ?? []);
	const [insecure, setInsecure] = useState(initial?.insecure ?? false);
	const [insecureHost, setInsecureHost] = useState(initial?.insecureHost ?? false);
	const [mtls, setMtls] = useState(Boolean(initial?.cert || initial?.key));
	const names = authListValues(subjectAltNames);
	const merged = useMergedEdits(
		initial,
		cleanEmpty({
			root: root.trim(),
			cert: mtls ? cert.trim() : undefined,
			key: mtls ? key.trim() : undefined,
			hostname: hostname.trim(),
			subjectAltNames: names,
			alpn,
			keyExchangeGroups: groups,
			insecure: insecure || undefined,
			insecureHost: insecureHost || undefined
		}) as LocalBackendTLS
	);
	const tip = (path: keyof LocalBackendTLS) =>
		props.help.field<LocalBackendTLS>('LocalBackendTLS', path);
	const skipped = [insecure && 'certificate trust', insecureHost && 'hostname'].filter(Boolean);
	if (initial?.spiffe) {
		return <UnsupportedInForm supports="certificate files" />;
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
			<AuthSteps
				steps={[
					{
						title: 'TLS settings',
						summary: [
							...(mtls ? ['mTLS'] : []),
							hostname.trim() || 'Backend hostname',
							root.trim() ? 'Custom CA' : 'System trust store',
							...names
						].join(' · '),
						content: (
							<>
								<Field label="Server name" path="hostname" tooltip={tip('hostname')}>
									<Input
										value={hostname}
										onChange={event => setHostname(event.target.value)}
										placeholder="Backend hostname"
									/>
								</Field>
								<Field label="Root CA bundle" path="root" tooltip={tip('root')}>
									<Input
										value={root}
										onChange={event => setRoot(event.target.value)}
										placeholder="System trust store"
									/>
								</Field>
								<AuthList
									label="Subject alternative names"
									noun="name"
									tooltip={tip('subjectAltNames')}
									values={subjectAltNames}
									onChange={setSubjectAltNames}
									placeholder="api.internal.example.com"
								/>
								<Checkbox checked={mtls} onChange={event => setMtls(event.target.checked)}>
									Use mTLS
								</Checkbox>
								{mtls && (
									<div className="form-grid">
										<Field
											label="Client certificate"
											path="cert"
											tooltip={tip('cert')}
											missing={!cert.trim()}
										>
											<Input
												value={cert}
												onChange={event => setCert(event.target.value)}
												placeholder="/etc/agentgateway/client.pem"
											/>
										</Field>
										<Field label="Client key" path="key" tooltip={tip('key')} missing={!key.trim()}>
											<Input
												value={key}
												onChange={event => setKey(event.target.value)}
												placeholder="/etc/agentgateway/client-key.pem"
											/>
										</Field>
									</div>
								)}{' '}
							</>
						)
					},
					{
						title: 'Advanced',
						summary: skipped.length
							? `Skipping ${skipped.join(' and ')} verification`
							: [...alpn, ...groups].join(', '),
						content: (
							<>
								<FieldGroup label="ALPN protocols" tooltip={tip('alpn')}>
									<Select<string[]>
										mode="tags"
										aria-label="ALPN protocols"
										value={alpn}
										onChange={setAlpn}
										placeholder="Gateway default"
										options={[
											{ value: 'h2', label: 'h2' },
											{ value: 'http/1.1', label: 'http/1.1' }
										]}
									/>
								</FieldGroup>
								<FieldGroup label="Key exchange groups" tooltip={tip('keyExchangeGroups')}>
									<Select<KeyExchangeGroup[]>
										mode="multiple"
										aria-label="Key exchange groups"
										value={groups}
										onChange={setGroups}
										placeholder="Gateway default"
										options={keyExchangeGroups.map(group => ({ value: group, label: group }))}
									/>
								</FieldGroup>
								<FieldGroup label="Insecure options">
									<div className="credential-row">
										<Checkbox
											checked={insecure}
											onChange={event => setInsecure(event.target.checked)}
										>
											Skip certificate verification
										</Checkbox>
										<Checkbox
											checked={insecureHost}
											onChange={event => setInsecureHost(event.target.checked)}
										>
											Skip hostname verification
										</Checkbox>
									</div>
								</FieldGroup>
							</>
						)
					}
				]}
			/>
		</form>
	);
}
