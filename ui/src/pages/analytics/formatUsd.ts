export function formatUsd(value: number, minimumFractionDigits = 0) {
	// Bad data reads as such rather than as a free request.
	if (!Number.isFinite(value)) return 'n/a';
	if (value === 0) return `$${(0).toFixed(Math.max(2, minimumFractionDigits))}`;
	const sign = value < 0 ? '-' : '';
	const abs = Math.abs(value);
	// Round first so 0.996 reads as $1.00.
	const rounded = Number(abs.toPrecision(2));
	if (rounded >= 1) {
		const digits = Math.max(2, minimumFractionDigits);
		return `${sign}$${abs.toLocaleString('en-US', {
			minimumFractionDigits: digits,
			maximumFractionDigits: digits
		})}`;
	}
	// Under $1, two significant digits. Fixed notation, since converting through a number would turn tiny values into `6e-7`.
	const significantDigits = 1 - Math.floor(Math.log10(rounded));
	if (minimumFractionDigits > significantDigits) {
		return `${sign}$${abs.toFixed(Math.min(100, minimumFractionDigits))}`;
	}
	return `${sign}$${rounded.toFixed(Math.min(100, significantDigits))}`;
}

export function usdFractionDigits(value: number) {
	const formatted = formatUsd(value);
	const decimal = formatted.indexOf('.');
	return decimal < 0 ? 0 : formatted.length - decimal - 1;
}

// Evenly spaced ticks from zero past `max`, with one digit count for every label.
export function usdAxisTicks(max: number, intervals = 4) {
	if (!Number.isFinite(max) || max <= 0) return { ticks: [0, 1], fractionDigits: 0 };
	const rawStep = max / intervals;
	const magnitude = 10 ** Math.floor(Math.log10(rawStep));
	const residual = rawStep / magnitude;
	const nice =
		residual <= 1 ? 1 : residual <= 2 ? 2 : residual <= 2.5 ? 2.5 : residual <= 5 ? 5 : 10;
	const step = nice * magnitude;
	const count = Math.ceil(Number((max / step).toPrecision(12)));
	const ticks = Array.from({ length: count + 1 }, (_, index) =>
		Number((index * step).toPrecision(12))
	);
	// Just enough digits to tell every step apart, and at least cents.
	const stepDigits = -Math.floor(Math.log10(step)) + (nice === 2.5 ? 1 : 0);
	const fractionDigits = Number.isInteger(step) ? 0 : Math.max(2, stepDigits);
	return { ticks, fractionDigits };
}

export function formatUsdTick(value: number, fractionDigits: number) {
	const digits = Math.min(20, fractionDigits);
	return `$${value.toLocaleString('en-US', {
		minimumFractionDigits: digits,
		maximumFractionDigits: digits
	})}`;
}
