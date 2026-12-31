import { Tag } from 'antd';
import { ChevronRight } from 'lucide-react';
import type { ComponentType } from 'react';

/** The contents of a `.policy-row`: what the policy is set to, or what it does while it is off. */
export function PolicyRowContent(props: {
	icon: ComponentType<{ size?: number }>;
	title: string;
	summary?: string;
	description: string;
	note?: string;
	enabled: boolean;
}) {
	return (
		<>
			<span className="policy-icon">
				<props.icon size={17} />
			</span>
			<span className="policy-row-text">
				<strong>{props.title}</strong>
				<small title={props.description}>{props.summary || props.description}</small>
			</span>
			{props.note ? <Tag color="purple">{props.note}</Tag> : null}
			{props.enabled ? <Tag color="success">Enabled</Tag> : null}
			<ChevronRight size={16} aria-hidden="true" />
		</>
	);
}
