import { createContext } from 'react';

// Set where a sign-in policy only identifies callers and enforcement is chosen elsewhere, so editors
// hide their own enforcement settings.
export const IdentifyOnlyContext = createContext(false);
