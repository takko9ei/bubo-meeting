import type { Segment } from './api'

export const transcriptTurnId = (meeting: number, index: number) => `transcript-${meeting}-turn-${index}`

export function focusTranscriptTurn(meeting: number, index: number) {
  const turn = document.getElementById(transcriptTurnId(meeting, index))
  turn?.focus({ preventScroll: true })
  turn?.scrollIntoView({ block: 'center' })
}

export function overlappingTurns(segments: Segment[], start: number, end: number) {
  if (start < 0 || end < start) return []
  return segments.flatMap((turn, index) => {
    const overlaps = start === end
      ? turn.start_ms <= start && turn.end_ms > start
      : turn.start_ms < end && turn.end_ms > start
    return overlaps ? [{ turn, index }] : []
  })
}

export function samePassage(left: Pick<Segment, 'start_ms' | 'end_ms' | 'text'>, right: Segment) {
  return left.start_ms === right.start_ms && left.end_ms === right.end_ms && left.text === right.text
}

export function resolveQuestionSource(segments: Segment[], source: Segment) {
  const overlaps = overlappingTurns(segments, source.start_ms, source.end_ms)
  const exact = overlaps.filter(({ turn }) => samePassage(source, turn))
  if (exact.length !== 1) return { status: 'stale' as const }
  const { turn, index } = exact[0]!
  if (turn.uncertain || turn.speaker === null || overlaps.some(entry => entry.turn.speaker !== turn.speaker)) {
    return { status: 'ambiguous' as const, index }
  }
  if (source.uncertain || source.speaker !== turn.speaker || source.speaker_name !== turn.speaker_name) {
    return { status: 'changed' as const, index }
  }
  return { status: 'verified' as const, index, speaker: turn.speaker_name }
}
