import BackgroundTasks
import SwiftUI
import UIKit

@main
struct OpenNASApp: App {
    @UIApplicationDelegateAdaptor(AppDelegate.self) private var delegate
    @Environment(\.scenePhase) private var scenePhase

    var body: some Scene {
        WindowGroup {
            WorkspaceView(model: WorkspaceModel.shared)
                .task(id: scenePhase) {
                    WorkspaceModel.shared.isActive = scenePhase == .active
                    if scenePhase == .active { await WorkspaceModel.shared.activate() }
                }
        }
    }
}

@MainActor
final class AppDelegate: NSObject, UIApplicationDelegate {
    private static var verificationID: String { (Bundle.main.bundleIdentifier ?? "org.opennas.client") + ".verify" }
    private static var backgroundEventsCompletion: (() -> Void)?

    func application(
        _ application: UIApplication, didFinishLaunchingWithOptions options: [UIApplication.LaunchOptionsKey: Any]?
    ) -> Bool {
        BGTaskScheduler.shared.register(forTaskWithIdentifier: Self.verificationID, using: nil) { task in
            guard let processing = task as? BGProcessingTask else {
                task.setTaskCompleted(success: false)
                return
            }
            Task { @MainActor in Self.processVerification(processing) }
        }
        OpenedFiles.clear()
        WorkspaceModel.shared.launchUploadSession()
        return true
    }

    func application(
        _ application: UIApplication, handleEventsForBackgroundURLSession identifier: String,
        completionHandler: @escaping () -> Void
    ) {
        guard identifier == BackgroundUploadCoordinator.sessionID else {
            completionHandler()
            return
        }
        Self.backgroundEventsCompletion = completionHandler
        WorkspaceModel.shared.restoreUploadSession()
    }

    static func finishURLSessionEvents() async {
        let model = WorkspaceModel.shared
        do {
            try await model.finishReceivingBackgroundEvents()
        } catch {
            model.message = WorkspaceModel.safeMessage(error)
        }
        await model.enterBackgroundEvents()
        if model.backgroundOutcomesPersisted { acknowledgeBackgroundEvents() }
    }

    static func acknowledgeBackgroundEvents() {
        let completion = backgroundEventsCompletion
        backgroundEventsCompletion = nil
        completion?()
    }

    static func scheduleVerification() {
        let request = BGProcessingTaskRequest(identifier: verificationID)
        request.requiresNetworkConnectivity = true
        request.requiresExternalPower = false
        request.earliestBeginDate = Date(timeIntervalSinceNow: 60)
        try? BGTaskScheduler.shared.submit(request)
    }

    private static func processVerification(_ task: BGProcessingTask) {
        let work = Task { @MainActor in
            let model = WorkspaceModel.shared
            let succeeded = await model.maintain(verify: true, fill: true)
            let status = model.status
            if model.queueEnabled || (status?.count(.transferring) ?? 0) > 0 || (status?.count(.uploaded) ?? 0) > 0 {
                scheduleVerification()
            }
            task.setTaskCompleted(success: succeeded)
        }
        task.expirationHandler = {
            work.cancel()
        }
    }
}
