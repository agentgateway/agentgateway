import { Button } from 'antd';
import { useState } from 'react';

export function InputSuggestions(props: {
	label: string;
	suggestions: readonly (string | { label: string; value: string })[];
	onPick: (value: string) => void;
	shape?: 'round';
	inline?: boolean;
}) {
	const [active, setActive] = useState(0);
	const count = props.suggestions.length;
	if (!count) return null;
	return (
		<div
			className={props.inline ? 'suggestion-row inline' : 'suggestion-row'}
			role="toolbar"
			aria-label={props.label}
		>
			{props.suggestions.map((item, index) => {
				const { label, value } = typeof item === 'string' ? { label: item, value: item } : item;
				return (
					<Button
						key={value}
						type={props.inline ? 'link' : 'default'}
						className={props.shape || props.inline ? undefined : 'table-action'}
						shape={props.shape}
						size="small"
						tabIndex={index === Math.min(active, count - 1) ? 0 : -1}
						onFocus={() => setActive(index)}
						onKeyDown={event => {
							if (event.key !== 'ArrowLeft' && event.key !== 'ArrowRight') return;
							event.preventDefault();
							const step = event.key === 'ArrowRight' ? 1 : -1;
							const buttons = event.currentTarget.parentElement?.querySelectorAll('button');
							buttons?.[(index + step + count) % count].focus();
						}}
						onClick={() => props.onPick(value)}
					>
						{label}
					</Button>
				);
			})}
		</div>
	);
}
