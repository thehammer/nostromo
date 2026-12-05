import Foundation

/// The Stand-up tab's data: the retained `standup_state` frame and the days fetched on request.
/// Main thread only. Report content lives in memory only (never on disk); the view state keeps fold state.
final class StandupStore: ObservableObject {
    static let shared = StandupStore()

    /// The `welcome.features` entry of a daemon that sends stand-up reports.
    static let featureName = "standup_reports_v1"

    /// The `welcome.features` entry of a daemon that can send a stand-up item to an agent.
    static let sendFeatureName = "standup_send_v1"

    /// The latest `standup_state`, nil until the first frame arrives.
    @Published private(set) var state: StandupState?
    /// Whether the connected daemon advertises `standup_reports_v1`.
    @Published var featureAvailable = true
    /// Whether the connected daemon advertises `standup_send_v1` (read at connect).
    @Published var sendAvailable = false
    /// Days fetched with `requestDay`, by date.
    @Published private(set) var daysByDate: [String: StandupDay] = [:]

    /// Sends a client frame. Set by `TeriBindings`; nil in tests that do not look at it.
    var sendFrame: ((StandupDayRequestFrame) -> Void)?

    private var pending: [String: String] = [:]   // request id -> date
    private var failedDates: Set<String> = []

    /// How long a `standup_day` request waits for its reply before it counts as failed.
    var requestTimeout: TimeInterval = 15

    init() {}

    /// Replace the retained state. A changed digest of the latest day drops any cached copy of that date.
    func apply(state new: StandupState) {
        if let latest = new.latest, let cached = daysByDate[latest.date], cached.digest != latest.digest {
            daysByDate.removeValue(forKey: latest.date)
        }
        // A day whose list entry changed (or went away) may have been rewritten: refetch it on demand.
        let old = state?.days ?? []
        for date in Array(daysByDate.keys) where old.first(where: { $0.date == date }) != new.days.first(where: { $0.date == date }) {
            daysByDate.removeValue(forKey: date)
        }
        if state != new { state = new }
    }

    /// Ask for `date`'s day unless it is cached or already requested.
    func requestDay(_ date: String) {
        guard featureAvailable, daysByDate[date] == nil, !pending.values.contains(date), let sendFrame else { return }
        failedDates.remove(date)
        let id = UUID().uuidString
        pending[id] = date
        objectWillChange.send()
        sendFrame(StandupDayRequestFrame(requestId: id, date: date))
        DispatchQueue.main.asyncAfter(deadline: .now() + requestTimeout) { [weak self] in
            self?.resolve(day: nil, requestId: id)   // ignored when the reply already came
        }
    }

    /// The reply to a `requestDay`. An unknown or stale request id is ignored.
    func resolve(day: StandupDay?, requestId: String) {
        guard let date = pending.removeValue(forKey: requestId) else { return }
        guard let day else { failedDates.insert(date); objectWillChange.send(); return }
        daysByDate[date] = day.restrictingLinks(toJiraHost: state?.jiraHost)
    }

    func requestFailed(date: String) -> Bool { failedDates.contains(date) }

    /// The connection went away: end requests in flight (their answers will never come).
    /// Each date waited for is marked failed, so the view says so instead of loading for ever.
    func connectionLost() {
        guard !pending.isEmpty else { return }
        failedDates.formUnion(pending.values)
        pending.removeAll()
        objectWillChange.send()
    }

    /// The day to show for `date`: the latest when it is that date, else a fetched one.
    func day(for date: String) -> StandupDay? {
        if let latest = state?.latest, latest.date == date { return latest }
        return daysByDate[date]
    }
}
