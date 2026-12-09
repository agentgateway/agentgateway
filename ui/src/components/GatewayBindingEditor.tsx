import { Input } from 'antd';

import { Dropdown, Field, FieldGroup } from '@/components/Primitives';
import { type Translate, useLocale } from '@/i18n';
import type { GatewayConfig } from '@/types';

const dedicatedPort = '__port__';
const automatic = '__automatic__';

export type GatewayBindingValue = {
	gateways?: string | string[] | null;
	port?: number | null;
};

export function GatewayBindingEditor(props: {
	config: GatewayConfig | null | undefined;
	value: GatewayBindingValue;
	defaultPort: number;
	portLabel?: string;
	gatewayLabel?: string;
	portTooltip?: string;
	portPlaceholder?: string;
	disabled?: boolean;
	onChange: (value: GatewayBindingValue) => void;
}) {
	const { t } = useLocale();
	const options = gatewayOptions(props.config, t);
	const gateway = firstGatewayRef(props.value.gateways);
	const hasDedicatedPort = props.value.port !== null && props.value.port !== undefined;
	const showDedicatedPort = !gateway && hasDedicatedPort;
	// With neither a gateway nor a port set, the gateway chooses where the surface is served.
	const selectedValue = gateway ?? (showDedicatedPort ? dedicatedPort : automatic);

	if (!options.length) {
		return (
			<PortField
				label={props.portLabel ?? t('Port')}
				tooltip={props.portTooltip}
				value={props.value.port}
				placeholder={props.portPlaceholder ?? String(props.defaultPort)}
				disabled={props.disabled}
				onChange={port => props.onChange({ port, gateways: null })}
			/>
		);
	}

	return (
		<>
			<FieldGroup label={props.gatewayLabel ?? t('Gateway')}>
				<Dropdown
					ariaLabel={props.gatewayLabel ?? t('Gateway')}
					value={selectedValue}
					options={
						gateway
							? options
							: [
									...(showDedicatedPort
										? []
										: [
												{
													value: automatic,
													label: t('Automatic'),
													description: t(
														'The default gateway when it serves HTTP, otherwise port {defaultPort}.',
														{ defaultPort: props.defaultPort }
													)
												}
											]),
									{
										value: dedicatedPort,
										label: t('Dedicated port'),
										description: t('Bind this surface on its own listener port.')
									},
									...options
								]
					}
					disabled={props.disabled}
					onChange={value => {
						if (value === automatic) {
							props.onChange({ gateways: null, port: null });
						} else if (value === dedicatedPort) {
							props.onChange({
								gateways: null,
								port: props.value.port ?? props.defaultPort
							});
						} else {
							props.onChange({ gateways: value, port: null });
						}
					}}
				/>
			</FieldGroup>
			{showDedicatedPort ? (
				<PortField
					label={props.portLabel ?? t('Port')}
					tooltip={props.portTooltip}
					value={props.value.port}
					placeholder={props.portPlaceholder ?? String(props.defaultPort)}
					disabled={props.disabled}
					onChange={port => props.onChange({ port, gateways: null })}
				/>
			) : null}
		</>
	);
}

function PortField(props: {
	label: string;
	tooltip?: string;
	value?: number | null;
	placeholder: string;
	disabled?: boolean;
	onChange: (port: number | null) => void;
}) {
	return (
		<Field label={props.label} tooltip={props.tooltip}>
			<Input
				value={props.value?.toString() ?? ''}
				disabled={props.disabled}
				onChange={event => {
					const parsed = Number(event.target.value);
					props.onChange(event.target.value.trim() && Number.isFinite(parsed) ? parsed : null);
				}}
				placeholder={props.placeholder}
			/>
		</Field>
	);
}

export function gatewayOptions(config: GatewayConfig | null | undefined, t: Translate) {
	return Object.entries(config?.gateways ?? {}).flatMap(([name, gateway]) => {
		const listeners = gateway.listeners ?? [];
		if (!listeners.length) {
			return [
				{
					value: name,
					label: name,
					description: gateway.port ? t('Port {port}', { port: gateway.port }) : undefined
				}
			];
		}
		return [
			{
				value: name,
				label: t('{name} (all listeners)', { name }),
				description: t('{count} listeners', { count: listeners.length })
			},
			...listeners.map((listener, index) => {
				const listenerName = listener.name ?? `listener${index}`;
				return {
					value: `${name}/${listenerName}`,
					label: `${name}/${listenerName}`,
					description: gateway.port ? t('Port {port}', { port: gateway.port }) : undefined
				};
			})
		];
	});
}

function firstGatewayRef(gateways: string | string[] | null | undefined) {
	if (Array.isArray(gateways)) return gateways[0];
	return gateways ?? undefined;
}
