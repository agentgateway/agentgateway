import { Button } from 'antd';
import { Check, Clipboard, Copy } from 'lucide-react';
import { useEffect, useState } from 'react';

import { copyToClipboard } from '@/clipboard';
import { Tooltip } from '@/components/Primitives';
import { tr } from '@/i18n';

const layouts = {
	toolbar: { className: '', icon: Clipboard, size: 16, labelKey: 'common.copy' },
	key: { className: 'table-action', icon: Copy, size: 14, labelKey: 'components.copy.copyKey' },
	icon: {
		className: 'copy-button',
		icon: Copy,
		size: 11,
		labelKey: 'components.copy.copyToClipboard'
	}
} as const;

export function CopyButton(props: {
	value: string;
	disabled?: boolean;
	layout?: keyof typeof layouts;
}) {
	const layout = props.layout ?? 'toolbar';
	const { className, icon, size, labelKey } = layouts[layout];
	const label = tr(labelKey);
	const [result, setResult] = useState<{ value: string; copied: boolean }>();
	const copied = result?.value === props.value ? result.copied : undefined;
	const isCopied = copied === true;
	const feedback =
		copied === undefined
			? undefined
			: copied
				? tr('common.copied')
				: tr('components.copy.copyFailed');
	const Icon = isCopied ? Check : icon;

	useEffect(() => {
		if (!result) return;
		const timeout = window.setTimeout(() => setResult(undefined), 1500);
		return () => window.clearTimeout(timeout);
	}, [result]);

	const button = (
		<Button
			type={layout === 'icon' ? 'text' : 'default'}
			size={layout === 'icon' ? 'small' : undefined}
			className={isCopied ? `${className} copied`.trim() : className}
			aria-label={feedback ?? label}
			title={layout === 'icon' ? (feedback ?? label) : undefined}
			disabled={props.disabled}
			icon={<Icon size={size} />}
			onClick={async () => {
				const ok = await copyToClipboard(props.value);
				setResult({ value: props.value, copied: ok });
			}}
		>
			{layout === 'toolbar' ? (feedback ?? label) : layout === 'key' ? tr('common.copy') : null}
		</Button>
	);
	return layout === 'key' ? <Tooltip content={feedback ?? label}>{button}</Tooltip> : button;
}
