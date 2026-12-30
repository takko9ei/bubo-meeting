import { Channel, invoke } from '@tauri-apps/api/core'

type NameSource = 'auto' | 'manual'
export type Meeting = { id: number; title: string; created_at_ms: number; title_source: NameSource }
export type Participant = { id: number; name: string; shortcut: number | null; color: string; source: NameSource }
export type AutomaticSpeaker = { label: string; name: string }
export type Segment = {
  start_ms: number
  end_ms: number
  speaker: number | string | null
  speaker_name: string
  text: string
  uncertain: boolean
}
export type SummaryItem = {
  text: string
  speaker?: string
  citations: { start_ms: number; end_ms: number; verified: boolean }[]
}
export type Summary = {
  title?: string
  codex_fallback_model?: string
  overview: SummaryItem[]
  topics: SummaryItem[]
  viewpoints: SummaryItem[]
  conclusions: SummaryItem[]
  actions: { item: SummaryItem; owner: string | null; due: string | null }[]
  open_questions: SummaryItem[]
}
type SpeechStageState = 'pending' | 'completed' | 'failed' | 'cancelled'
export type SpeechStatus = {
  asr: SpeechStageState
  diarization: SpeechStageState | 'protected'
  has_saved_transcript: boolean
  has_cluster_choices: boolean
}
export type SelectedPassage = Pick<Segment, 'start_ms' | 'end_ms' | 'text'> & { index: number }
export type QuestionRequest = {
  request_id: string
  question: string
  passages: SelectedPassage[]
  consent: boolean
}
export type MeetingQuestion = {
  id: number
  question: string
  answer: {
    status: 'answered' | 'insufficient'
    sources: Segment[]
    conflicting?: boolean
    points?: { text: string; source_index: number }[]
  }
}
export type MeetingView = {
  meeting: Meeting
  participants: Participant[]
  segments: Segment[]
  speaker_undo?: Pick<Segment, 'start_ms' | 'end_ms'> | null
  speech_status?: SpeechStatus | null
  questions?: MeetingQuestion[]
  notes: { at_ms: number | null; text: string }[]
  summary: Summary | null
  summary_error?: string
  summary_error_detail?: string | null
  glossary: string[]
  speaker_mappings: Record<string, number>
  automatic_speakers: AutomaticSpeaker[]
  audio: { total_duration_ms: number; chunks: unknown[] }
  audio_health?: 'empty' | 'saved' | 'recovered' | 'unavailable' | 'transcript_mismatch'
}
export type InputDevice = { id: string; name: string; is_default: boolean }
export type Recording = {
  meeting: number
  state: 'idle' | 'recording' | 'paused' | 'finalizing'
  elapsed_ms: number
}
export type RecordingSwitch = { at_ms: number; participant: number | null }
export type LiveSwitch = RecordingSwitch & { id: number; shortcut?: number; confirmed?: boolean }
export type InputLevel = { rms: number; peak: number; elapsed_ms: number }
export type Level = InputLevel & { meeting: number }
export type AudioError = { message: string; microphone: boolean }
export type Progress = {
  meeting: number
  stage: 'models' | 'vad' | 'transcribing' | 'transcript_saved' | 'diarizing' | 'saving' | 'completed' | 'cancelled' | 'failed'
  percent: number
  message: string | null
}
export type Bootstrap = {
  acknowledged: boolean
  meetings: Meeting[]
  recording: Recording | null
  recording_switches: RecordingSwitch[]
  processing: Progress | null
  importing: number | null
  summary_enabled: boolean
  preferences: Preferences
  asr_model: AsrModel
}

export type Preferences = {
  codex_path: string
  codex_model: string
  summary_timeout_secs: number
  chinese_prompt: boolean
  restore_punctuation: boolean
  glossary: string[]
}

export type SummaryStage = 'preflight' | 'waiting_for_model' | 'checking_citations' |
  { checking_connection: number }

const summaryStageLabels = {
  preflight: '预检中', waiting_for_model: '等待模型', checking_citations: '校验引用',
}

export function summaryStageLabel(stage: SummaryStage) {
  if (typeof stage === 'string') return summaryStageLabels[stage]
  return '正在用合成样本自检 Codex 连接'
}

export type CodexStatus = {
  path: string | null
  version: string | null
  source: 'auto' | 'bridge' | 'manual' | null
  error_code: string | null
  error: string | null
  error_detail: string | null
  connection_report?: string | null
  effective_model?: string | null
  model_provider?: string | null

}

export type AsrModel = 'large_v3_turbo' | 'base'
export const ASR_MODELS: Record<AsrModel, string> = {
  large_v3_turbo: 'Whisper large-v3-turbo · q5_0',
  base: 'Whisper base',
}

export type SaveFormat = 'markdown' | 'txt' | 'json'
export type CaptureControl = 'pause' | 'resume' | 'stop'

export const api = {
  bootstrap: () => invoke<Bootstrap>('bootstrap'),
  setSummaryEnabled: (enabled: boolean) => invoke("set_summary_enabled", { enabled }),
  setPreferences: (preferences: Preferences) => invoke<Preferences>('set_preferences', { preferences }),
  codexStatus: () => invoke<CodexStatus>('codex_status'),
  reprobeCodex: (onProgress: (stage: SummaryStage) => void) =>
    invoke<CodexStatus>('reprobe_codex', { progress: new Channel(onProgress) }),
  setAsrModel: (model: AsrModel) => invoke('set_asr_model', { model }),
  generateSummary: (meeting: number, onProgress: (stage: SummaryStage) => void) =>
    invoke('generate_summary', { meeting, consent: true, progress: new Channel(onProgress) }),
  askMeetingQuestion: (meeting: number, request: QuestionRequest) => invoke<void>('ask_meeting_question', { meeting, request }),
  cancelSummary: (meeting: number) => invoke('cancel_summary', { meeting }),
  acceptPrivacy: () => invoke('accept_privacy'),
  listMeetings: () => invoke<Meeting[]>('list_meetings'),
  openMeeting: (meeting: number) => invoke<MeetingView>('open_meeting', { meeting }),
  createMeeting: () => invoke<Meeting>('create_meeting'),
  renameMeeting: (meeting: number, name: string) => invoke<Meeting>('rename_meeting', { meeting, name }),
  meetingAudioDuration: (meeting: number) => invoke<number>('meeting_audio_duration', { meeting }),
  deleteMeeting: (meeting: number) => invoke('delete_meeting', { meeting }),
  listInputs: () => invoke<InputDevice[]>('list_inputs'),
  record: (meeting: number, device: string | null) => invoke('start_recording', { meeting, device }),
  testMicrophone: (device: string | null, onLevel: (level: InputLevel) => void) =>
    invoke('test_microphone', { device, levels: new Channel(onLevel) }),
  openMicrophoneSettings: () => invoke('open_microphone_settings'),
  control: (meeting: number, control: CaptureControl) => invoke('control_recording', { meeting, control }),
  mark: (meeting: number, participant: number | null, shortcut?: number) =>
    invoke<{ at_ms: number; resolved: Participant | null }>('mark_speaker', {
      meeting, participant, ...(shortcut === undefined ? {} : { shortcut }),
    }),
  importAudio: (meeting: number) => invoke<boolean>('import_audio', { meeting }),
  process: (meeting: number, language: string, expectedSpeakers: number | null, fresh: boolean) =>
    invoke('start_pipeline', {
      meeting,
      options: {
        language: language === 'auto' ? 'auto' : { locked: language },
        expected_speakers: expectedSpeakers,
        fresh,
      },
    }),
  retryDiarization: (meeting: number, expectedSpeakers: number | null) =>
    invoke('retry_diarization', { meeting, expectedSpeakers }),
  cancel: (meeting: number) => invoke('cancel_pipeline', { meeting }),
  addParticipant: (meeting: number, name: string) => invoke('add_participant', { meeting, name }),
  renameParticipant: (meeting: number, participant: number, name: string) =>
    invoke('rename_participant', { meeting, participant, name }),
  correctSegment: (meeting: number, segment: Segment, participant: number | null) =>
    invoke('correct_segment', { meeting, startMs: segment.start_ms, endMs: segment.end_ms, participant }),
  nameSegment: (meeting: number, segment: Segment, newName: string) =>
    invoke('correct_segment', { meeting, startMs: segment.start_ms, endMs: segment.end_ms, participant: null, newName }),
  undoSegmentCorrection: (meeting: number) => invoke('undo_segment_correction', { meeting }),
  renameSpeaker: (meeting: number, label: string, name: string) => invoke('rename_speaker', { meeting, label, name }),
  assignSpeaker: (meeting: number, label: string, participant: number | null) =>
    invoke('map_speaker', { meeting, label, participant }),
  mergeSpeakers: (meeting: number, source: string, target: string) =>
    invoke('merge_speakers', { meeting, source, target }),
  saveNotes: (meeting: number, text: string) => invoke('save_notes', { meeting, text }),
  exportMeeting: (meeting: number, format: SaveFormat) => invoke<boolean>('export_meeting', { meeting, format }),
}

export function timestamp(ms: number) {
  const seconds = Math.floor(ms / 1000)
  return [Math.floor(seconds / 3600), Math.floor(seconds / 60) % 60, seconds % 60]
    .map(value => String(value).padStart(2, '0')).join(':')
}
