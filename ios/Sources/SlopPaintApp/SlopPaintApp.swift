import Foundation
import AppShellFFI

@main
enum SlopPaintEntry {
    static func main() {
        let code = sloppaint_ios_main()
        Foundation.exit(code)
    }
}
