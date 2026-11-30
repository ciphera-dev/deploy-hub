import { createFileRoute } from "@tanstack/react-router";

import { MonitoringPage } from "@/features/monitoring/MonitoringPage";

export const Route = createFileRoute("/_app/monitoring")({
  staticData: { title: "Monitoring" },
  component: MonitoringPage,
});
