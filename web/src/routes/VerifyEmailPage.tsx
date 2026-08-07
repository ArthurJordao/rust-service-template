import { useEffect, useState } from "react";
import { Link, useSearchParams } from "react-router-dom";
import { verifyEmail } from "@/api/auth";
import { Card } from "@/components/ui/card";

export function VerifyEmailPage() {
  const [params] = useSearchParams();
  const token = params.get("token") ?? "";
  const [status, setStatus] = useState<"pending" | "ok" | "error">(token ? "pending" : "error");

  useEffect(() => {
    if (!token) return;
    let active = true;
    verifyEmail(token)
      .then(() => { if (active) setStatus("ok"); })
      .catch(() => { if (active) setStatus("error"); });
    return () => { active = false; };
  }, [token]);

  return (
    <div className="mx-auto mt-24 max-w-sm">
      <Card className="p-6">
        <h1 className="mb-4 text-xl font-semibold">Email verification</h1>
        {status === "pending" && <p className="text-sm text-muted-foreground">Verifying…</p>}
        {status === "ok" && <p className="text-sm">Your email is verified. You can now sign in.</p>}
        {status === "error" && (
          <p className="text-sm text-destructive">This verification link is invalid or has expired.</p>
        )}
        <p className="mt-4 text-sm"><Link to="/login" className="underline">Go to sign in</Link></p>
      </Card>
    </div>
  );
}
