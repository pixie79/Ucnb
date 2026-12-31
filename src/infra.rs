//! The platform file turned into a CloudFormation template: everything jobs run on
//! (cluster, task definition, function, roles, log groups, schedule group, the history
//! bucket) and who is told when one fails. `ucnb jobs infra` prints it; deploying it is
//! the platform team's own pipeline's work.
//!
//! Resources are named from the ARNs already in the platform file, so the schedules
//! `ucnb jobs apply` makes point at what this template makes.

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};

use crate::schedule::Infra;

/// The levels a job's `importance` can be, loudest first.
pub const LEVELS: [&str; 4] = ["critical", "high", "normal", "low"];
/// What SNS can deliver to without more resources. Slack: a channel's email address, or
/// through PagerDuty.
const PROTOCOLS: [&str; 5] = ["email", "email-json", "https", "sms", "sqs"];

/// Everything wrong with the `stack` section. Each starts with the file.
pub fn problems(infra: &Infra) -> Vec<String> {
    let Some(stack) = &infra.stack else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut say = |problem: String| out.push(format!("infra/platform.yaml: stack: {problem}"));
    if stack.image.trim().is_empty() {
        say("image must be the job image's address in ECR".into());
    }
    for (level, subscribers) in &stack.alerts {
        if !LEVELS.contains(&level.as_str()) {
            say(format!(
                "alerts: {level:?} is not an importance: use one of {}",
                LEVELS.join(", ")
            ));
        }
        for subscriber in subscribers {
            if !PROTOCOLS.contains(&subscriber.protocol.as_str()) {
                say(format!(
                    "alerts: {level}: protocol {:?} must be one of {}",
                    subscriber.protocol,
                    PROTOCOLS.join(", ")
                ));
            }
        }
    }
    out
}

/// The last part of an ARN: the name the resource was given.
fn name_in(arn: &str) -> &str {
    arn.rsplit([':', '/']).next().unwrap_or(arn)
}

fn role(name: Option<&str>, service: &str, managed: Vec<Value>, statements: Vec<Value>) -> Value {
    let mut properties = json!({
        "AssumeRolePolicyDocument": {"Version": "2012-10-17", "Statement": [{
            "Effect": "Allow",
            "Principal": {"Service": service},
            "Action": "sts:AssumeRole",
        }]},
    });
    if let Some(name) = name {
        properties["RoleName"] = json!(name);
    }
    if !managed.is_empty() {
        properties["ManagedPolicyArns"] = json!(managed);
    }
    if !statements.is_empty() {
        properties["Policies"] = json!([{
            "PolicyName": "ucnb",
            "PolicyDocument": {"Version": "2012-10-17", "Statement": statements},
        }]);
    }
    json!({"Type": "AWS::IAM::Role", "Properties": properties})
}

fn aws_policy(path: &str) -> Value {
    json!({"Fn::Sub": format!("arn:${{AWS::Partition}}:iam::aws:policy/{path}")})
}

/// The template, as JSON (which CloudFormation takes as it takes YAML).
pub fn template(infra: &Infra) -> Result<Value> {
    let stack = infra
        .stack
        .as_ref()
        .context("infra/platform.yaml has no stack section: what to make")?;
    if let Some(problem) = problems(infra).first() {
        bail!("{problem}");
    }
    let group = &infra.schedule_group;
    let mut made = Map::new();
    let mut add = |name: &str, resource: Value| {
        made.insert(name.to_owned(), resource);
    };
    let get = |name: &str, what: &str| json!({"Fn::GetAtt": [name, what]});
    let logs = |name: String| {
        json!({"Type": "AWS::Logs::LogGroup", "Properties": {
            "LogGroupName": name, "RetentionInDays": stack.log_retention_days,
        }})
    };

    // What a job itself may do: the policies named, and the run history if it is here.
    let job_policies: Vec<Value> = stack.job_policies.iter().map(|arn| json!(arn)).collect();
    let mut job_may = Vec::new();
    if let Some(bucket) = &stack.history_bucket {
        add(
            "HistoryBucket",
            json!({
                "Type": "AWS::S3::Bucket",
                // The history outlives the stack.
                "DeletionPolicy": "Retain",
                "UpdateReplacePolicy": "Retain",
                "Properties": {
                    "BucketName": bucket,
                    "PublicAccessBlockConfiguration": {
                        "BlockPublicAcls": true, "BlockPublicPolicy": true,
                        "IgnorePublicAcls": true, "RestrictPublicBuckets": true,
                    },
                    "BucketEncryption": {"ServerSideEncryptionConfiguration": [
                        {"ServerSideEncryptionByDefault": {"SSEAlgorithm": "AES256"}},
                    ]},
                },
            }),
        );
        job_may.push(json!({"Effect": "Allow", "Action": "s3:ListBucket", "Resource": get("HistoryBucket", "Arn")}));
        job_may.push(json!({
            "Effect": "Allow",
            "Action": ["s3:GetObject", "s3:PutObject", "s3:DeleteObject"],
            "Resource": {"Fn::Sub": "${HistoryBucket.Arn}/*"},
        }));
    }

    add(
        "ScheduleGroup",
        json!({"Type": "AWS::Scheduler::ScheduleGroup", "Properties": {"Name": group}}),
    );
    // What the scheduler may start, and nothing else.
    let mut scheduler_may = Vec::new();
    // The log groups a failure is looked for in.
    let mut log_groups = Vec::new();

    if let Some(lambda) = &infra.lambda {
        let function = name_in(&lambda.function);
        add("FunctionLogs", logs(format!("/aws/lambda/{function}")));
        let mut managed = vec![aws_policy("service-role/AWSLambdaBasicExecutionRole")];
        managed.extend(job_policies.clone());
        add(
            "FunctionRole",
            role(None, "lambda.amazonaws.com", managed, job_may.clone()),
        );
        add(
            "Function",
            json!({
                "Type": "AWS::Lambda::Function",
                "DependsOn": "FunctionLogs",
                "Properties": {
                    "FunctionName": function,
                    "PackageType": "Image",
                    "Code": {"ImageUri": stack.image},
                    "Architectures": ["arm64"],
                    "MemorySize": lambda.memory_mb,
                    "Timeout": lambda.timeout,
                    "Role": get("FunctionRole", "Arn"),
                },
            }),
        );
        // A job that fails is not run again behind the schedule's back.
        add(
            "FunctionRetries",
            json!({"Type": "AWS::Lambda::EventInvokeConfig", "Properties": {
                "FunctionName": {"Ref": "Function"}, "Qualifier": "$LATEST", "MaximumRetryAttempts": 0,
            }}),
        );
        scheduler_may.push(json!({
            "Effect": "Allow", "Action": "lambda:InvokeFunction", "Resource": get("Function", "Arn"),
        }));
        log_groups.push(("Function", "FunctionLogs"));
    }

    if let Some(fargate) = &infra.fargate {
        let family = name_in(&fargate.task_definition);
        add(
            "Cluster",
            json!({"Type": "AWS::ECS::Cluster", "Properties": {
                "ClusterName": name_in(&fargate.cluster),
            }}),
        );
        add("TaskLogs", logs(format!("/ecs/{family}")));
        add(
            "ExecutionRole",
            role(
                None,
                "ecs-tasks.amazonaws.com",
                vec![aws_policy("service-role/AmazonECSTaskExecutionRolePolicy")],
                Vec::new(),
            ),
        );
        add(
            "TaskRole",
            role(
                None,
                "ecs-tasks.amazonaws.com",
                job_policies.clone(),
                job_may.clone(),
            ),
        );
        add(
            "TaskDefinition",
            json!({"Type": "AWS::ECS::TaskDefinition", "Properties": {
                "Family": family,
                "RequiresCompatibilities": ["FARGATE"],
                "NetworkMode": "awsvpc",
                // The smallest size: each schedule sets its job's own.
                "Cpu": "256",
                "Memory": "512",
                "RuntimePlatform": {"CpuArchitecture": "ARM64", "OperatingSystemFamily": "LINUX"},
                "ExecutionRoleArn": get("ExecutionRole", "Arn"),
                "TaskRoleArn": get("TaskRole", "Arn"),
                "ContainerDefinitions": [{
                    "Name": fargate.container,
                    "Image": stack.image,
                    "Essential": true,
                    "LogConfiguration": {"LogDriver": "awslogs", "Options": {
                        "awslogs-group": {"Ref": "TaskLogs"},
                        "awslogs-region": {"Ref": "AWS::Region"},
                        "awslogs-stream-prefix": "job",
                    }},
                }],
            }}),
        );
        scheduler_may.push(json!({
            "Effect": "Allow",
            "Action": "ecs:RunTask",
            // Any revision of this family, on this cluster only.
            "Resource": {"Fn::Sub": format!(
                "arn:${{AWS::Partition}}:ecs:${{AWS::Region}}:${{AWS::AccountId}}:task-definition/{family}:*"
            )},
            "Condition": {"ArnEquals": {"ecs:cluster": get("Cluster", "Arn")}},
        }));
        scheduler_may.push(json!({
            "Effect": "Allow",
            "Action": "iam:PassRole",
            "Resource": [get("ExecutionRole", "Arn"), get("TaskRole", "Arn")],
            "Condition": {"StringEquals": {"iam:PassedToService": "ecs-tasks.amazonaws.com"}},
        }));
        log_groups.push(("Task", "TaskLogs"));
    }

    add(
        "SchedulerRole",
        role(
            Some(name_in(&infra.scheduler_role)),
            "scheduler.amazonaws.com",
            Vec::new(),
            scheduler_may,
        ),
    );

    // Alerts: a topic for each importance that names someone, and an alarm on the
    // status line every job ends with (`{"ucnb_job":…,"status":…,"importance":…}`).
    let mut loudest = None;
    for level in LEVELS {
        let Some(subscribers) = stack.alerts.get(level) else {
            continue;
        };
        let title = format!("{}{}", level[..1].to_uppercase(), &level[1..]);
        let topic = format!("{title}Topic");
        loudest.get_or_insert(topic.clone());
        add(
            &topic,
            json!({"Type": "AWS::SNS::Topic", "Properties": {
                "TopicName": format!("{group}-{level}"),
                "Subscription": subscribers.iter().map(|s| json!({
                    "Protocol": s.protocol, "Endpoint": s.endpoint,
                })).collect::<Vec<_>>(),
            }}),
        );
        let metric = format!("{group}-failed-{level}");
        for (on, group_name) in &log_groups {
            add(
                &format!("{title}Failed{on}"),
                json!({"Type": "AWS::Logs::MetricFilter", "Properties": {
                    "LogGroupName": {"Ref": group_name},
                    "FilterPattern": format!("{{ ($.importance = \"{level}\") && ($.status != \"ok\") }}"),
                    "MetricTransformations": [{
                        "MetricNamespace": "ucnb", "MetricName": metric, "MetricValue": "1",
                    }],
                }}),
            );
        }
        add(
            &format!("{title}Alarm"),
            alarm(
                &metric,
                &format!(
                    "A ucnb job of importance {level} did not end ok. To see which and why: ucnb jobs status --failed"
                ),
                &topic,
            ),
        );
    }

    // A run the platform itself ended leaves no status line: those go to the loudest
    // topic there is, since which job it was is not known here.
    if let Some(topic) = &loudest {
        if infra.lambda.is_some() {
            let metric = format!("{group}-killed");
            add(
                "KilledFunction",
                json!({"Type": "AWS::Logs::MetricFilter", "Properties": {
                    "LogGroupName": {"Ref": "FunctionLogs"},
                    // What Lambda writes when it ends a run for time or memory.
                    "FilterPattern": "?\"Task timed out\" ?\"Runtime.ExitError\"",
                    "MetricTransformations": [{
                        "MetricNamespace": "ucnb", "MetricName": metric, "MetricValue": "1",
                    }],
                }}),
            );
            add(
                "KilledAlarm",
                alarm(
                    &metric,
                    "Lambda ended a ucnb job itself (its own time or memory limit): the job left no record. To see what is missing: ucnb jobs status --failed",
                    topic,
                ),
            );
        }
        if infra.fargate.is_some() {
            add(
                "KilledTask",
                json!({"Type": "AWS::Events::Rule", "Properties": {
                    "Description": "A ucnb job's task was stopped by the platform, or never started",
                    "EventPattern": {
                        "source": ["aws.ecs"],
                        "detail-type": ["ECS Task State Change"],
                        "detail": {
                            "clusterArn": [get("Cluster", "Arn")],
                            "lastStatus": ["STOPPED"],
                            // 1, 124 and 125 are ucnb's own: it has said why itself.
                            "$or": [
                                {"containers": {"exitCode": [{"anything-but": [0, 1, 124, 125]}]}},
                                {"stopCode": ["TaskFailedToStart"]},
                            ],
                        },
                    },
                    "Targets": [{"Arn": {"Ref": topic}, "Id": "topic"}],
                }}),
            );
            add(
                "KilledTaskMayTell",
                json!({"Type": "AWS::SNS::TopicPolicy", "Properties": {
                    "Topics": [{"Ref": topic}],
                    "PolicyDocument": {"Version": "2012-10-17", "Statement": [{
                        "Effect": "Allow",
                        "Principal": {"Service": "events.amazonaws.com"},
                        "Action": "sns:Publish",
                        "Resource": {"Ref": topic},
                    }]},
                }}),
            );
        }
    }

    Ok(json!({
        "AWSTemplateFormatVersion": "2010-09-09",
        "Description": format!("ucnb jobs: where they run and who is told when one fails ({group}). Written by ucnb jobs infra: change infra/platform.yaml, not this."),
        "Resources": made,
    }))
}

/// An alarm that tells a topic whenever a metric counts anything.
fn alarm(metric: &str, description: &str, topic: &str) -> Value {
    json!({"Type": "AWS::CloudWatch::Alarm", "Properties": {
        "AlarmName": metric,
        "AlarmDescription": description,
        "Namespace": "ucnb",
        "MetricName": metric,
        "Statistic": "Sum",
        "Period": 60,
        "EvaluationPeriods": 1,
        "Threshold": 0,
        "ComparisonOperator": "GreaterThanThreshold",
        "TreatMissingData": "notBreaching",
        "AlarmActions": [{"Ref": topic}],
    }})
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLATFORM: &str = include_str!("../examples/jobs-repo/infra/platform.yaml");

    /// Every `Ref` and `Fn::GetAtt` in a value, as the names they point at.
    fn pointed_at(value: &Value, out: &mut Vec<String>) {
        match value {
            Value::Object(map) => {
                for (key, inner) in map {
                    match (key.as_str(), inner) {
                        ("Ref", Value::String(name)) => out.push(name.clone()),
                        ("Fn::GetAtt", Value::Array(parts)) => {
                            out.push(parts[0].as_str().unwrap().to_owned())
                        }
                        ("DependsOn", Value::String(name)) => out.push(name.clone()),
                        _ => pointed_at(inner, out),
                    }
                }
            }
            Value::Array(items) => items.iter().for_each(|item| pointed_at(item, out)),
            _ => {}
        }
    }

    #[test]
    fn the_example_platform_becomes_a_template_that_holds_together() {
        let infra: Infra = serde_norway::from_str(PLATFORM).unwrap();
        assert!(problems(&infra).is_empty(), "{:?}", problems(&infra));
        let template = template(&infra).unwrap();
        let made = template["Resources"].as_object().unwrap();
        // Named as the platform file's ARNs name them, so the schedules find them.
        assert_eq!(made["Function"]["Properties"]["FunctionName"], "ucnb-jobs");
        assert_eq!(
            made["Function"]["Properties"]["Architectures"],
            json!(["arm64"])
        );
        assert_eq!(made["Cluster"]["Properties"]["ClusterName"], "ucnb");
        assert_eq!(made["TaskDefinition"]["Properties"]["Family"], "ucnb");
        assert_eq!(
            made["SchedulerRole"]["Properties"]["RoleName"],
            "ucnb-scheduler"
        );
        assert_eq!(made["ScheduleGroup"]["Properties"]["Name"], "ucnb-jobs");
        assert_eq!(made["HistoryBucket"]["DeletionPolicy"], "Retain");
        // A topic, a filter on each platform's log and an alarm for each level named;
        // nothing for a level nobody is told about.
        for level in ["Critical", "High"] {
            for part in ["Topic", "FailedFunction", "FailedTask", "Alarm"] {
                assert!(
                    made.contains_key(&format!("{level}{part}")),
                    "{level}{part}"
                );
            }
        }
        assert!(
            !made
                .keys()
                .any(|name| name.starts_with("Normal") || name.starts_with("Low"))
        );
        assert_eq!(
            made["CriticalFailedTask"]["Properties"]["FilterPattern"],
            "{ ($.importance = \"critical\") && ($.status != \"ok\") }"
        );
        // What the platform ends itself goes to the loudest topic.
        assert_eq!(
            made["KilledAlarm"]["Properties"]["AlarmActions"],
            json!([{"Ref": "CriticalTopic"}])
        );
        assert_eq!(
            made["KilledTask"]["Properties"]["Targets"][0]["Arn"],
            json!({"Ref": "CriticalTopic"})
        );
        // Everything pointed at is there.
        let mut names = Vec::new();
        pointed_at(&template, &mut names);
        for name in names {
            assert!(
                made.contains_key(&name) || name.starts_with("AWS::"),
                "{name} is not made"
            );
        }
        let text = template.to_string();
        for sub in text.split("${").skip(1) {
            let name = sub.split(['}', '.']).next().unwrap();
            assert!(
                made.contains_key(name) || name.starts_with("AWS::"),
                "${{{name}}} is not made"
            );
        }
    }

    #[test]
    fn a_platform_with_less_makes_less_and_mistakes_are_said() {
        // Lambda alone, nobody to tell, no bucket.
        let text = "region: eu-west-1\nschedule_group: g\nscheduler_role: arn:aws:iam::1:role/s\njob_root: /work\nlambda: {function: 'arn:aws:lambda:eu-west-1:1:function:f', memory_mb: 1024, timeout: 900}\nstack: {image: i}\n";
        let infra: Infra = serde_norway::from_str(text).unwrap();
        let made = template(&infra).unwrap();
        let mut names: Vec<&str> = made["Resources"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                "Function",
                "FunctionLogs",
                "FunctionRetries",
                "FunctionRole",
                "ScheduleGroup",
                "SchedulerRole"
            ]
        );

        let none: Infra = serde_norway::from_str(&text.replace("stack: {image: i}\n", "")).unwrap();
        assert!(
            template(&none)
                .unwrap_err()
                .to_string()
                .contains("no stack section")
        );
        let wrong = text.replace(
            "{image: i}",
            "{image: i, alerts: {urgent: [], high: [{protocol: slack, endpoint: x}]}}",
        );
        let wrong: Infra = serde_norway::from_str(&wrong).unwrap();
        let said = problems(&wrong).join("\n");
        assert!(
            said.contains("\"urgent\" is not an importance") && said.contains("protocol \"slack\""),
            "{said}"
        );
        assert!(template(&wrong).is_err());
    }
}
