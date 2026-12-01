use super::*;

impl Renderer {
    pub fn log_ready(&self) {
        let message = "Type help for commands.";
        self.inner
            .services
            .console
            .log_success(Component::Terminal, message);
    }

    pub fn inform(&self, message: &str) {
        self.inner
            .services
            .console
            .log_write(Component::Terminal, message);
        self.inner.services.console.notice(Color::Gray, message);
    }

    pub fn success(&self, message: &str) {
        self.inner
            .services
            .console
            .log_success(Component::Terminal, message);
        self.inner.services.console.notice(Color::White, message);
    }

    pub fn warn(&self, message: &str) {
        self.inner
            .services
            .console
            .log_warn(Component::Terminal, message);
        self.inner.services.console.notice(Color::Yellow, message);
    }

    pub fn error(&self, message: &str) {
        self.inner
            .services
            .console
            .log_error(Component::Terminal, message);
        self.inner.services.console.notice(Color::Red, message);
    }
}
