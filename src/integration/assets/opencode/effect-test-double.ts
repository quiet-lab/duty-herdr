import { mock } from "bun:test";

type TestScope = {
  tasks: Set<Promise<unknown>>;
  cleanups: Set<() => unknown>;
  errors: unknown[];
};

type TestEffect = {
  kind: string;
  value?: unknown;
  pipe: (...operations: Array<(value: any) => any>) => any;
  [Symbol.iterator]: () => Iterator<TestEffect, unknown, unknown>;
};

function effect(kind: string, value?: unknown): TestEffect {
  const self: TestEffect = {
    kind,
    value,
    pipe(...operations) {
      return operations.reduce((current, operation) => operation(current), self);
    },
    [Symbol.iterator]() {
      let yielded = false;
      return {
        next(input?: unknown) {
          if (yielded) return { done: true, value: input };
          yielded = true;
          return { done: false, value: self };
        },
      };
    },
  };
  return self;
}

async function evaluate(current: any, scope?: TestScope): Promise<unknown> {
  if (!current?.kind) return current;
  if (current.kind === "provide") {
    return evaluate(current.value.effect, current.value.scope);
  }
  switch (current.kind) {
    case "success":
      return current.value;
    case "failure":
      throw current.value;
    case "sync":
      return current.value();
    case "promise":
      return current.value();
    case "catchCause":
      try {
        return await evaluate(current.value.effect, scope);
      } catch (error) {
        return evaluate(current.value.handler(error), scope);
      }
    case "fork": {
      if (!scope) throw new Error("forkScoped requires a scope");
      const task = evaluate(current.value, scope);
      scope.tasks.add(task);
      task.catch((error) => scope.errors.push(error)).finally(() => scope.tasks.delete(task));
      return undefined;
    }
    case "stream": {
      const iterator = current.value.iterable[Symbol.asyncIterator]();
      const cleanup = () => iterator.return?.();
      scope?.cleanups.add(cleanup);
      try {
        while (true) {
          const step = await iterator.next();
          if (step.done) return undefined;
          await evaluate(current.value.handler(step.value), scope);
        }
      } finally {
        scope?.cleanups.delete(cleanup);
      }
    }
    case "gen": {
      const iterator = current.value();
      let method: "next" | "throw" = "next";
      let input: unknown;
      while (true) {
        const step = iterator[method](input);
        if (step.done) return step.value;
        try {
          input = await evaluate(step.value, scope);
          method = "next";
        } catch (error) {
          input = error;
          method = "throw";
        }
      }
    }
    default:
      throw new Error(`unknown test effect ${current.kind}`);
  }
}

export const Effect = {
  void: effect("success"),
  succeed: (value: unknown) => effect("success", value),
  fail: (error: unknown) => effect("failure", error),
  sync: (evaluateSync: () => unknown) => effect("sync", evaluateSync),
  promise: (evaluatePromise: () => Promise<unknown>) => effect("promise", evaluatePromise),
  gen: (generator: () => Generator) => effect("gen", generator),
  catchCause: (handler: (error: unknown) => TestEffect) => (inner: TestEffect) =>
    effect("catchCause", { effect: inner, handler }),
  forkScoped: (_options?: { startImmediately?: boolean }) => (inner: TestEffect) =>
    effect("fork", inner),
  runPromise: (inner: TestEffect) => evaluate(inner),
};

export const Stream = {
  fromAsyncIterable(iterable: AsyncIterable<unknown>, _onError: (error: unknown) => unknown) {
    return {
      iterable,
      pipe(...operations: Array<(value: any) => any>) {
        return operations.reduce((current, operation) => operation(current), this);
      },
    };
  },
  runForEach(handler: (event: unknown) => TestEffect) {
    return (stream: { iterable: AsyncIterable<unknown> }) =>
      effect("stream", { iterable: stream.iterable, handler });
  },
};

export const Scope = {
  makeUnsafe(): TestScope {
    return { tasks: new Set(), cleanups: new Set(), errors: [] };
  },
  provide(scope: TestScope) {
    return (inner: TestEffect) => effect("provide", { effect: inner, scope });
  },
  close(scope: TestScope, _exit: unknown) {
    return Effect.promise(async () => {
      for (const cleanup of [...scope.cleanups].reverse()) await cleanup();
      await Promise.all([...scope.tasks]);
      if (scope.errors.length) throw scope.errors[0];
    });
  },
};

export const Exit = { void: { _tag: "Success", value: undefined } };

mock.module("effect", () => ({ Effect, Stream }));
