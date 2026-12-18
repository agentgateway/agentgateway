import { Button } from 'antd';
import { Check, Clipboard, Copy, X } from 'lucide-react';
import { useEffect, useState } from 'react';

import { copyToClipboard } from '@/clipboard';
import { Tooltip } from '@/components/Primitives';

const layouts = {
	toolbar: { className: '', icon: Clipboard, size: 16, label: 'Copy' },
	key: { className: 'table-action', icon: Copy, size: 14, label: 'Copy key' },
	icon: { className: 'copy-button', icon: Copy, size: 11, label: 'Copy to clipboard' }
};

export function CopyButton(props: {
	value: string;
	disabled?: boolean;
	compact?: boolean;
	layout?: keyof typeof layouts;
	/** Accessible name while idle, such as `Copy version`. */
	label?: string;
}) {
	const layout = props.layout ?? 'toolbar';
	const { className, icon, size } = layouts[layout];
	const label = props.label ?? layouts[layout].label;
	const [result, setResult] = useState<{ value: string; copied: boolean }>();
	const feedback =
		result?.value === props.value ? (result.copied ? 'Copied' : 'Copy failed') : undefined;
	const Icon = feedback === 'Copied' ? Check : feedback === 'Copy failed' ? X : icon;

	useEffect(() => {
		if (!result) return;
		const timeout = window.setTimeout(() => setResult(undefined), 1500);
		return () => window.clearTimeout(timeout);
	}, [result]);

	const button = (
		<Button
			type={layout === 'icon' ? 'text' : 'default'}
			size={layout === 'icon' ? 'small' : undefined}
			className={feedback === 'Copied' ? `${className} copied`.trim() : className}
			aria-label={feedback ?? label}
			title={layout === 'icon' ? (feedback ?? label) : undefined}
			disabled={props.disabled}
			icon={<Icon size={size} />}
			onClick={async () => {
				const copied = await copyToClipboard(props.value);
				setResult({ value: props.value, copied });
			}}
		>
			{layout === 'toolbar'
				? (feedback ?? layouts.toolbar.label)
				: layout === 'key' && !props.compact
					? 'Copy'
					: null}
		</Button>
	);
	return layout === 'key' ? <Tooltip content={feedback ?? label}>{button}</Tooltip> : button;
}
