/** Per-process UI anchors only: never store transcript bodies or persist across accounts. */
export interface TranscriptPosition { index: number; itemId: number; inset: number; historyRevision?: string }
export const chatReadingPositions = new Map<string, TranscriptPosition>();
