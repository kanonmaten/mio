import Foundation

/// Chooses where an owned transcription core ends: at a natural pause 8–22 s into the core,
/// so words and speaker turns are not split. Energy only (20 ms mean-square frames over the
/// 16 kHz mono PCM the assembler already holds); it keeps no audio of its own.
///
/// A request is at most 1 s left context + 22 s core + 1 s right context = 24 s, which is
/// exactly API v1's limit (384,000 samples, 768,044 WAV bytes).
struct SpeechPauseDetector: Sendable {
    static let sampleRate = 16_000
    /// 20 ms. The assembler's one-second context (50 frames) keeps its buffer frame-aligned.
    static let frameSamples = 320

    var minimumCoreFrames = 400      // 8 s
    var maximumCoreFrames = 1_100    // 22 s
    var contextFrames = 50           // 1 s right context must exist after the cut
    var pauseFrames = 15             // 300 ms of quiet frames counts as a pause
    /// Early cuts need audible content: the loud reference (90th percentile, mean-square
    /// Int16 units) must exceed this (about −47 dBFS), and the room next to a pause must hold
    /// something 6 dB over its own tone.
    var speechFloor = 20_000.0
    var speechOverNoise = 4.0
    /// A pause frame is at most twice the room tone around it or 3 % of the loud reference,
    /// whichever is higher. The room tone is the quiet quarter of the 0.6 s around the frame:
    /// the loudest frames there (a chair, a cough, one loud word) never lift it, and measuring
    /// close to the frame keeps it the room the pause sits in instead of a percentile of up to
    /// 23 s of speech.
    var pauseOverNoise = 2.0
    var pauseFractionOfSpeech = 0.03

    /// Mean square of each complete frame from `firstFrame` on, as little-endian Int16 PCM.
    static func frameEnergies(_ pcm: Data, from firstFrame: Int = 0) -> [Double] {
        let frameBytes = frameSamples * 2
        let complete = pcm.count / frameBytes
        guard complete > firstFrame else { return [] }
        return pcm.withUnsafeBytes { (raw: UnsafeRawBufferPointer) -> [Double] in
            (max(0, firstFrame)..<complete).map { (frame: Int) -> Double in
                var sum = 0.0
                let base = frame * frameBytes
                for sample in 0..<frameSamples {
                    let value = Double(Int16(littleEndian: raw.loadUnaligned(fromByteOffset: base + sample * 2, as: Int16.self)))
                    sum += value * value
                }
                return sum / Double(frameSamples)
            }
        }
    }

    /// The exclusive core end, in frames counted from `energies[0]`, or nil to wait for more
    /// audio. The first clear pause after the minimum wins (lowest latency); once the
    /// maximum core plus right context is buffered, the quietest window is forced, preferring
    /// the latest equal candidate so silence and steady noise produce few, long requests.
    func coreEnd(energies: [Double], coreStart: Int) -> Int? {
        let available = energies.count
        let half = pauseFrames / 2
        let earliest = coreStart + minimumCoreFrames
        let latest = coreStart + maximumCoreFrames
        guard coreStart >= 0, available - contextFrames >= earliest else { return nil }
        let window = energies[coreStart..<available].sorted()
        let loud = window[min(window.count - 1, window.count * 9 / 10)]
        if loud >= speechFloor {
            let lastCut = min(latest, available - contextFrames)
            var run = 0
            var opening = 0.0
            // From the start of the core, so a pause that begins before the minimum still counts when
            // it lasts past it. Where the scan begins must not decide whether a pause was opened.
            var frame = coreStart
            while frame < available {
                let (room, near) = levels(energies, around: frame, from: coreStart, to: available)
                // The threshold is fixed where the pause opened: a room that grows louder during
                // the pause must not lift it, or resumed speech would keep counting as a pause.
                let threshold = run > 0 ? opening : max(room * pauseOverNoise, loud * pauseFractionOfSpeech)
                // Hysteresis: every frame of the run stays under the threshold, and a run may
                // only open where the room is still louder than its own tone. Silence and steady
                // noise therefore never open one — they wait for the forced cut — while a pause
                // that began next to speech keeps counting however long it lasts.
                let quiet = energies[frame] <= threshold
                if quiet && (run > 0 || near >= room * speechOverNoise) {
                    if run == 0 { opening = threshold }
                    run += 1
                } else {
                    run = 0
                }
                let cut = frame - pauseFrames + 1 + half
                if cut > lastCut { break }
                if run >= pauseFrames, cut >= earliest { return cut }
                frame += 1
            }
        }
        guard available >= latest + contextFrames else { return nil }
        var best = earliest
        var bestEnergy = Double.infinity
        for cut in earliest...latest {
            var sum = 0.0
            for frame in (cut - half)..<(cut - half + pauseFrames) { sum += energies[frame] }
            if sum <= bestEnergy { best = cut; bestEnergy = sum }
        }
        return best
    }

    /// The room tone at a frame and the loud quarter of the same short window, both from
    /// `pauseFrames` on either side so a 300 ms pause fills about half of what is measured.
    /// The quiet quarter is the room; the loud quarter is what the room has over it, which is
    /// how a cut can tell speech that stopped from a room that never had any.
    private func levels(_ energies: [Double], around frame: Int,
                        from lower: Int, to upper: Int) -> (room: Double, near: Double) {
        let window = energies[max(lower, frame - pauseFrames)..<min(upper, frame + pauseFrames + 1)].sorted()
        return (window[window.count / 4], window[window.count * 3 / 4])
    }
}
