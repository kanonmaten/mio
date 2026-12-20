import Foundation
#if canImport(Security)
import Security
#endif

/// Own words from the phone (plan phase 4, contract "Egna ord från telefonen"). When she corrects
/// a word or a short phrase in an ended session, Mio may ask whether it should become an own word
/// in Pianissimo's word list on the PC. The word goes only to Pianissimo over Tailscale, never to
/// the gateway or an AI provider, is never logged or kept in diagnostics, and a failure never
/// affects transcription.
enum MioVocabulary {
    static let maximumBytes = 100

    /// The word or short phrase the correction put in, when the correction replaces exactly one
    /// run of words with another. Nil for a deletion, a pure change of case or punctuation, a
    /// longer rewrite or anything the server would refuse.
    static func candidate(original: String, correction: String) -> String? {
        let before = words(original), after = words(correction)
        guard !after.isEmpty, before != after else { return nil }
        var prefix = 0
        while prefix < before.count, prefix < after.count, before[prefix] == after[prefix] { prefix += 1 }
        var suffix = 0
        while suffix < before.count - prefix, suffix < after.count - prefix,
              before[before.count - 1 - suffix] == after[after.count - 1 - suffix] { suffix += 1 }
        let replaced = Array(before[prefix..<(before.count - suffix)])
        let inserted = Array(after[prefix..<(after.count - suffix)])
        guard !inserted.isEmpty, !replaced.isEmpty else { return nil }
        let phrase = inserted.map(trimmedPunctuation).filter { !$0.isEmpty }.joined(separator: " ")
        // Only case or punctuation changed: nothing new for the decoder to learn.
        guard normalized(phrase) != normalized(replaced.map(trimmedPunctuation).joined(separator: " ")) else { return nil }
        return validPhrase(phrase)
    }

    /// The server's rule: trimmed, 1–100 bytes UTF-8, one line without control characters, not a comment.
    static func validPhrase(_ value: String) -> String? {
        let phrase = value.trimmingCharacters(in: .whitespacesAndNewlines)
        guard (1...maximumBytes).contains(phrase.utf8.count), !phrase.hasPrefix("#"),
              !phrase.unicodeScalars.contains(where: { CharacterSet.controlCharacters.contains($0) || CharacterSet.newlines.contains($0) })
        else { return nil }
        return phrase
    }

    static func requestBody(_ phrase: String) throws -> Data {
        guard let phrase = validPhrase(phrase) else { throw MioVocabularyError.invalidPhrase }
        let data = try JSONEncoder().encode(["phrase": phrase])
        guard data.count <= 1_024 else { throw MioVocabularyError.invalidPhrase }
        return data
    }

    static func normalized(_ text: String) -> String {
        text.folding(options: [.caseInsensitive, .widthInsensitive], locale: Locale(identifier: "sv-SE"))
            .lowercased(with: Locale(identifier: "sv-SE"))
    }

    private static func words(_ text: String) -> [String] {
        text.split(whereSeparator: { $0.isWhitespace }).map(String.init)
    }

    private static func trimmedPunctuation(_ word: String) -> String {
        word.trimmingCharacters(in: .punctuationCharacters.union(.symbols).subtracting(CharacterSet(charactersIn: "+#&")))
    }
}

/// Pianissimo's answer to `POST /v1/vocabulary`: `{"added": true, "vocabulary": 37}`.
struct MioVocabularyReply: Decodable, Equatable, Sendable {
    let added: Bool
    let vocabulary: Int

    static func decode(_ data: Data) throws -> Self {
        guard data.count <= 4_096, let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              // Superset: a newer Pianissimo may add fields; the word is already saved then.
              Set(object.keys).isSuperset(of: ["added", "vocabulary"]),
              let reply = try? JSONDecoder().decode(Self.self, from: data), (0...500).contains(reply.vocabulary)
        else { throw MioVocabularyError.invalidResponse }
        return reply
    }
}

enum MioVocabularyError: LocalizedError, Equatable {
    case invalidPhrase, unauthorized, full, tooLarge, unavailable, storageFailed, invalidResponse, network, keychain

    /// HTTP status from Pianissimo (contract: 400 `invalid_phrase`, 401, 409 `vocabulary_full`, 413;
    /// the server also answers 415 `json_required`, 408 `body_timeout` and 507 `vocabulary_storage_failed`).
    static func http(_ status: Int) -> Self {
        switch status {
        case 400, 415: .invalidPhrase
        case 507: .storageFailed
        case 401, 403: .unauthorized
        case 409: .full
        case 413: .tooLarge
        case 404, 405: .unavailable
        default: .network
        }
    }

    /// One sentence; resending is always her own choice from the correction.
    var errorDescription: String? {
        switch self {
        case .invalidPhrase, .tooLarge: "Datorn tog inte emot ordet. Korta det eller ta bort tecken som # och radbrytningar."
        case .unauthorized: "Datorn godkände inte parningen. Para telefonen med datorn igen i Inställningar."
        case .full: "Ordlistan på datorn är full. Ta bort ord i Mio Kontroll och försök sedan igen."
        case .unavailable: "Datorns transkription tar inte emot egna ord ännu. Uppdatera Pianissimo på datorn."
        case .storageFailed: "Datorn kunde inte spara ordet. Kontrollera att datorns disk har plats och försök igen."
        case .invalidResponse, .network: "Ordet kom inte fram till datorn. Försök igen när datorn är nåbar."
        case .keychain: "Kunde inte komma åt ordloggens nyckel. Lås upp telefonen och försök igen."
        }
    }
}

/// Which corrections Mio has already asked about, so it never asks about the same word twice.
/// Holds HMAC-SHA256 hashes of the normalized phrase under a random key kept in the Keychain
/// (`MioVocabularyKey`), never the words themselves: without the key the stored hashes cannot be
/// matched against candidate words offline. The unkeyed FNV-1a log (v1) is discarded on first
/// read, never migrated — its hashes cannot be re-keyed without the original words, which are
/// never stored.
struct MioVocabularyAskedLog: Codable, Equatable, Sendable {
    static let storeKey = "mio.vocabulary.asked.v2"
    static let legacyKey = "mio.vocabulary.asked.v1"
    static let maximumEntries = 1_000

    var hashes: [Data] = []

    static func load(from defaults: UserDefaults) -> Self {
        // One-time cleanup: the old unkeyed log is dropped, not decoded into the keyed format.
        discardLegacyLog(in: defaults)
        guard let data = defaults.data(forKey: storeKey), let log = try? JSONDecoder().decode(Self.self, from: data) else { return Self() }
        return log
    }

    /// Drops the old unkeyed FNV-1a log at launch, before any correction has run, so its hashes
    /// cannot linger in UserDefaults while the Keychain is unreadable or no word was ever asked
    /// about. Idempotent; `load` and `reset` remove the same key too.
    static func discardLegacyLog(in defaults: UserDefaults) {
        defaults.removeObject(forKey: legacyKey)
    }

    /// A nil key (the Keychain is unreadable, e.g. before the first unlock) matches nothing, so
    /// a locked Keychain never blocks a correction; the word may simply be asked about again.
    static func hasAsked(_ phrase: String, in defaults: UserDefaults, key: Data?) -> Bool {
        guard let key else { return false }
        return load(from: defaults).hashes.contains(hash(phrase, key: key))
    }

    static func record(_ phrase: String, in defaults: UserDefaults, key: Data?) {
        guard let key else { return }
        var log = load(from: defaults)
        let value = hash(phrase, key: key)
        guard !log.hashes.contains(value) else { return }
        log.hashes.append(value)
        log.hashes = Array(log.hashes.suffix(maximumEntries))
        if let data = try? JSONEncoder().encode(log) { defaults.set(data, forKey: storeKey) }
    }

    static func reset(in defaults: UserDefaults) {
        defaults.removeObject(forKey: storeKey)
        defaults.removeObject(forKey: legacyKey)
    }

    /// HMAC-SHA256 of the normalized phrase under `key`. Stable across launches (unlike Swift's
    /// seeded `Hasher`); the key, not the phrase, is the secret.
    static func hash(_ phrase: String, key: Data) -> Data {
        MioHMACSHA256.authenticate(Data(MioVocabulary.normalized(phrase).utf8), key: key)
    }
}

/// The asked-log's HMAC key: 32 random bytes generated once and kept in the Keychain, so the
/// hashes in UserDefaults are useless without it. Never stored in UserDefaults, never exported,
/// and bound to this device (`kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`), like the
/// pairing tokens in MioCloudService.
enum MioVocabularyKey {
    static let byteCount = 32

    /// The shared key, created on first use. Nil only while the Keychain is unreadable (before
    /// the first unlock after boot); the log then matches and records nothing rather than
    /// blocking anything. Portable builds (swift-core) have no Keychain and return nil; tests
    /// inject a key instead.
    static func shared() -> Data? {
        #if canImport(Security)
        if let stored = read() { return stored }
        var generator = SystemRandomNumberGenerator()
        let generated = Data((0..<byteCount).map { _ in UInt8.random(in: .min ... .max, using: &generator) })
        // SecItemAdd answers errSecDuplicateItem when another caller won the race; the stored
        // key is then the one to use, never the locally generated one.
        guard add(generated) else { return read() }
        return generated
        #else
        return nil
        #endif
    }

    /// Removes the key when all data is deleted. Throws when the Keychain refuses, so the
    /// deletion reports failure instead of claiming success while the key remains.
    static func reset() throws {
        #if canImport(Security)
        let status = SecItemDelete(query as CFDictionary)
        guard status == errSecSuccess || status == errSecItemNotFound else { throw MioVocabularyError.keychain }
        #endif
    }

    #if canImport(Security)
    private static let service = "app.mio.assistant.vocabulary"
    private static let account = "asked-log-key"

    private static var query: [String: Any] {
        [kSecClass as String: kSecClassGenericPassword,
         kSecAttrService as String: service,
         kSecAttrAccount as String: account]
    }

    private static func read() -> Data? {
        var lookup = query
        lookup[kSecReturnData as String] = true
        lookup[kSecMatchLimit as String] = kSecMatchLimitOne
        var result: CFTypeRef?
        guard SecItemCopyMatching(lookup as CFDictionary, &result) == errSecSuccess,
              let data = result as? Data, data.count == byteCount else { return nil }
        return data
    }

    private static func add(_ key: Data) -> Bool {
        let item = query.merging([kSecValueData as String: key,
                                  kSecAttrAccessible as String: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly]) { _, new in new }
        return SecItemAdd(item as CFDictionary, nil) == errSecSuccess
    }
    #endif
}

/// SHA-256 (FIPS 180-4) and HMAC-SHA256 (RFC 2104) in pure Swift. The portable build (swift-core)
/// has no CryptoKit or CommonCrypto, and one implementation on every platform keeps the asked-log
/// hashes identical everywhere. Meant for the log's short phrases, not a general crypto library.
enum MioHMACSHA256 {
    private static let roundConstants: [UInt32] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2
    ]

    static func sha256(_ data: Data) -> Data {
        var hash: [UInt32] = [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
                              0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19]
        var message = [UInt8](data)
        let bitLength = UInt64(message.count) * 8
        message.append(0x80)
        while message.count % 64 != 56 { message.append(0) }
        for shift in stride(from: 56, through: 0, by: -8) {
            message.append(UInt8(truncatingIfNeeded: bitLength >> shift))
        }
        var words = [UInt32](repeating: 0, count: 64)
        for chunk in stride(from: 0, to: message.count, by: 64) {
            for t in 0..<16 {
                let i = chunk + t * 4
                words[t] = UInt32(message[i]) << 24 | UInt32(message[i + 1]) << 16
                    | UInt32(message[i + 2]) << 8 | UInt32(message[i + 3])
            }
            for t in 16..<64 {
                let s0 = rotateRight(words[t - 15], by: 7) ^ rotateRight(words[t - 15], by: 18) ^ (words[t - 15] >> 3)
                let s1 = rotateRight(words[t - 2], by: 17) ^ rotateRight(words[t - 2], by: 19) ^ (words[t - 2] >> 10)
                words[t] = words[t - 16] &+ s0 &+ words[t - 7] &+ s1
            }
            var a = hash[0], b = hash[1], c = hash[2], d = hash[3]
            var e = hash[4], f = hash[5], g = hash[6], h = hash[7]
            for t in 0..<64 {
                let s1 = rotateRight(e, by: 6) ^ rotateRight(e, by: 11) ^ rotateRight(e, by: 25)
                let choice = (e & f) ^ (~e & g)
                let temp1 = h &+ s1 &+ choice &+ roundConstants[t] &+ words[t]
                let s0 = rotateRight(a, by: 2) ^ rotateRight(a, by: 13) ^ rotateRight(a, by: 22)
                let majority = (a & b) ^ (a & c) ^ (b & c)
                let temp2 = s0 &+ majority
                h = g; g = f; f = e; e = d &+ temp1; d = c; c = b; b = a; a = temp1 &+ temp2
            }
            hash[0] &+= a; hash[1] &+= b; hash[2] &+= c; hash[3] &+= d
            hash[4] &+= e; hash[5] &+= f; hash[6] &+= g; hash[7] &+= h
        }
        var digest = Data()
        for value in hash {
            for shift in stride(from: 24, through: 0, by: -8) {
                digest.append(UInt8(truncatingIfNeeded: value >> shift))
            }
        }
        return digest
    }

    /// HMAC-SHA256 over `message` with `key`: a key longer than the 64-byte block is hashed
    /// first, a shorter one is zero-padded to the block size.
    static func authenticate(_ message: Data, key: Data) -> Data {
        let blockSize = 64
        var keyBytes = [UInt8](key)
        if keyBytes.count > blockSize { keyBytes = [UInt8](sha256(Data(keyBytes))) }
        keyBytes.append(contentsOf: repeatElement(UInt8(0), count: blockSize - keyBytes.count))
        let inner = sha256(Data(keyBytes.map { $0 ^ 0x36 }) + message)
        return sha256(Data(keyBytes.map { $0 ^ 0x5c }) + inner)
    }

    private static func rotateRight(_ value: UInt32, by amount: UInt32) -> UInt32 {
        (value >> amount) | (value << (32 - amount))
    }
}

/// The question after a correction: "Ska ”X” bli ett eget ord?".
struct MioVocabularyOffer: Identifiable, Equatable, Sendable {
    let id = UUID()
    let sessionID: UUID
    let segmentID: UUID
    let phrase: String
}
